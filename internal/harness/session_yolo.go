package harness

import (
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

// YOLO is trusted per-session state, not authority recovered from model messages
// or a copied journal. Missing, malformed and non-private files default to off.
func sessionYolo(stateDir, session string) bool {
	dir, ok := scopeDir(stateDir, session)
	if !ok {
		return false
	}
	info, err := os.Lstat(dir)
	if err != nil || !info.IsDir() || info.Mode().Perm()&0o077 != 0 {
		return false
	}
	file, err := os.OpenFile(filepath.Join(dir, "yolo.json"), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return false
	}
	defer cleanup.Close(file)
	info, err = file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 || info.Size() > 1024 {
		return false
	}
	data, err := io.ReadAll(io.LimitReader(file, 1025))
	if err != nil {
		return false
	}
	var saved struct {
		Enabled bool `json:"enabled"`
	}
	return json.Unmarshal(data, &saved, json.RejectUnknownMembers(true)) == nil && saved.Enabled
}

func saveSessionYolo(stateDir, session string, enabled bool) error {
	dir, ok := scopeDir(stateDir, session)
	if !ok {
		return errors.New("invalid session identity")
	}
	if err := EnsurePrivateDir(dir); err != nil {
		return err
	}
	if info, err := os.Lstat(dir); err != nil {
		return err
	} else if !info.IsDir() {
		return errors.New("session settings directory must not be a symlink")
	}
	data, err := json.Marshal(struct {
		Enabled bool `json:"enabled"`
	}{enabled})
	if err != nil {
		return err
	}
	temporary, err := os.CreateTemp(dir, ".tmp-yolo-*")
	if err != nil {
		return err
	}
	defer cleanup.Remove(temporary.Name())
	defer cleanup.Close(temporary)
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := temporary.Close(); err != nil {
		return err
	}
	if err := os.Rename(temporary.Name(), filepath.Join(dir, "yolo.json")); err != nil {
		return err
	}
	directory, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer cleanup.Close(directory)
	return directory.Sync()
}

func restoreSessionYolo(config *Config, session string) {
	config.Yolo = !config.ReadOnlyHost && sessionYolo(config.StateDir, session)
	if config.Yolo {
		config.Mode = policy.ModeExec
		config.Profile = nil
	}
}
