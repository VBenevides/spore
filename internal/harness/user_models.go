package harness

// Owner-only, locked, atomic storage for explicitly added provider and model
// pairs. New pairs live in <workspace>/.spore/models.json. The legacy
// <state>/models.json catalog is still read but never written.

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
)

const (
	userModelLimit        = 128
	userModelBytes        = 65_536
	userModelLockAttempts = 200
	userModelLockStep     = 10 * time.Millisecond
)

type userModel struct {
	Kind  models.Kind
	Model string
}

func validateModelID(model string) error {
	if model == "" || len(model) > 256 ||
		strings.ContainsFunc(model, func(r rune) bool { return unicode.IsSpace(r) || unicode.IsControl(r) }) {
		return errors.New("invalid model identifier")
	}
	return nil
}

func routeKind(name string) (models.Kind, error) {
	kind, ok := ParseProviderName(name)
	if !ok {
		return kind, errors.New("unknown provider; use codex, claude, commandcode, commandcode-sub, openai, openai-compatible, oapi_{name}, anthropic, opencode, or opencode-go")
	}
	return kind, nil
}

func openPrivateModelFile(path string, create bool) (*os.File, error) {
	flags := os.O_RDONLY
	if create {
		flags = os.O_RDWR | os.O_CREATE
	}
	file, err := os.OpenFile(path, flags|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o600)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err == nil && !info.Mode().IsRegular() {
		err = errors.New("model catalog must be a regular file")
	}
	if err == nil {
		stat, ok := info.Sys().(*syscall.Stat_t)
		if info.Mode().Perm()&0o077 != 0 || !ok || int(stat.Uid) != os.Geteuid() || stat.Nlink != 1 {
			err = errors.New("model catalog must be private and owned by this user")
		}
	}
	if err != nil {
		cleanup.Close(file)
		return nil, err
	}
	return file, nil
}

// userModelDir resolves <workspace>/.spore without following a symlink. It
// returns "" when the directory is missing and create is false.
func userModelDir(workspace string, create bool) (string, error) {
	directory := filepath.Join(workspace, ".spore")
	info, err := os.Lstat(directory)
	if errors.Is(err, fs.ErrNotExist) {
		if !create {
			return "", nil
		}
		if err := os.Mkdir(directory, 0o700); err != nil && !errors.Is(err, fs.ErrExist) {
			return "", err
		}
		info, err = os.Lstat(directory)
	}
	if err != nil {
		return "", err
	}
	if !info.IsDir() {
		return "", errors.New("workspace model catalog directory must be a real directory")
	}
	if stat, ok := info.Sys().(*syscall.Stat_t); !ok || int(stat.Uid) != os.Geteuid() {
		return "", errors.New("workspace model catalog directory must be owned by this user")
	}
	return directory, nil
}

// lockUserModels waits up to two seconds for a competing writer.
func lockUserModels(directory, name string) (*os.File, error) {
	file, err := openPrivateModelFile(filepath.Join(directory, name), true)
	if err != nil {
		return nil, err
	}
	for attempt := 0; ; attempt++ {
		err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return file, nil
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) || attempt >= userModelLockAttempts {
			cleanup.Close(file)
			if errors.Is(err, syscall.EWOULDBLOCK) {
				err = errors.New("the model catalog is busy")
			}
			return nil, err
		}
		time.Sleep(userModelLockStep)
	}
}

func loadUserModels(directory string) ([]userModel, error) {
	file, err := openPrivateModelFile(filepath.Join(directory, "models.json"), false)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(file)
	data, err := io.ReadAll(io.LimitReader(file, userModelBytes+1))
	if err != nil {
		return nil, err
	}
	if len(data) > userModelBytes {
		return nil, errors.New("saved model catalog exceeds 64 KiB")
	}
	invalid := errors.New("saved model catalog has an invalid format")
	object, ok := parseObject(data)
	if !ok || len(object) != 2 || string(object["version"]) != "1" {
		return nil, invalid
	}
	entries, ok := parseArray(object["models"])
	if !ok || len(entries) > userModelLimit {
		return nil, invalid
	}
	var saved []userModel
	for _, raw := range entries {
		entry, ok := parseObject(raw)
		if !ok || len(entry) != 2 {
			return nil, invalid
		}
		provider, hasProvider := objectString(entry, "provider")
		model, hasModel := objectString(entry, "model")
		if !hasProvider || !hasModel {
			return nil, invalid
		}
		kind, err := routeKind(provider)
		if err != nil {
			return nil, err
		}
		if err := validateModelID(model); err != nil {
			return nil, err
		}
		if slices.Contains(saved, userModel{kind, model}) {
			return nil, invalid
		}
		saved = append(saved, userModel{kind, model})
	}
	return saved, nil
}

func readLockedUserModels(directory, lockName string) ([]userModel, error) {
	lock, err := lockUserModels(directory, lockName)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(lock)
	return loadUserModels(directory)
}

// readWorkspaceModels does not create a missing .spore.
func readWorkspaceModels(workspace string) ([]userModel, error) {
	directory, err := userModelDir(workspace, false)
	if err != nil || directory == "" {
		return nil, err
	}
	return readLockedUserModels(directory, ".models.lock")
}

func readLegacyModels(stateDir string) ([]userModel, error) {
	return readLockedUserModels(stateDir, "models.lock")
}

// editUserModels changes the workspace catalog under its lock.
func editUserModels(workspace string, create bool, edit func([]userModel) ([]userModel, error)) error {
	directory, err := userModelDir(workspace, create)
	if err != nil {
		return err
	}
	if directory == "" {
		return errors.New("workspace model catalog directory is unavailable")
	}
	lock, err := lockUserModels(directory, ".models.lock")
	if err != nil {
		return err
	}
	defer cleanup.Close(lock)
	saved, err := loadUserModels(directory)
	if err != nil {
		return err
	}
	next, err := edit(saved)
	if err != nil {
		return err
	}
	return writeUserModels(directory, next)
}

func addUserModel(workspace string, kind models.Kind, model string) error {
	return editUserModels(workspace, true, func(saved []userModel) ([]userModel, error) {
		// A retry rewrites the file, which also confirms durability.
		if slices.Contains(saved, userModel{kind, model}) {
			return saved, nil
		}
		if len(saved) >= userModelLimit {
			return nil, errors.New("saved model catalog is full (128 entries)")
		}
		return append(saved, userModel{kind, model}), nil
	})
}

// removeUserModel refuses a pair that was not added explicitly.
func removeUserModel(workspace string, kind models.Kind, model string) error {
	return editUserModels(workspace, false, func(saved []userModel) ([]userModel, error) {
		index := slices.Index(saved, userModel{kind, model})
		if index < 0 {
			return nil, fmt.Errorf("%s / %s is not in the saved model catalog", ProviderName(kind), model)
		}
		return slices.Delete(saved, index, index+1), nil
	})
}

// writeUserModels replaces the catalog with one atomic rename.
func writeUserModels(directory string, saved []userModel) (err error) {
	entries := []map[string]string{}
	for _, entry := range saved {
		entries = append(entries, map[string]string{"provider": ProviderName(entry.Kind), "model": entry.Model})
	}
	data := mustJSON(map[string]any{"version": 1, "models": entries})
	if len(data) > userModelBytes {
		return errors.New("saved model catalog exceeds 64 KiB")
	}
	var random [8]byte
	_, _ = rand.Read(random[:])
	temporary := filepath.Join(directory, ".models-"+hex.EncodeToString(random[:])+".tmp")
	file, err := os.OpenFile(temporary, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	defer func() {
		if err != nil {
			_ = os.Remove(temporary)
		}
	}()
	_, err = file.Write(data)
	if err == nil {
		err = file.Sync()
	}
	if err = errors.Join(err, file.Close()); err != nil {
		return err
	}
	if err = os.Rename(temporary, filepath.Join(directory, "models.json")); err != nil {
		return err
	}
	parent, err := os.Open(directory)
	if err != nil {
		return err
	}
	defer cleanup.Close(parent)
	return parent.Sync()
}
