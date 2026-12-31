package harness

import (
	"errors"
	"io"
	"math"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

const trashRetention = 7 * 24 * 60 * 60 * time.Second

type tombstone struct {
	DeletedAt uint64 `json:"deleted_at"`
}

func trashPath(stateDir, id string) string {
	return filepath.Join(stateDir, "trash", id+".json")
}

func validateTrashID(id string) error {
	if !protocol.ValidDisplaySession(id) {
		return errors.New("invalid session identifier")
	}
	return nil
}

func trashContains(stateDir, id string) bool {
	_, err := os.Lstat(trashPath(stateDir, id))
	return err == nil
}

func trashDeletedAt(stateDir, id string) (time.Time, error) {
	if err := validateTrashID(id); err != nil {
		return time.Time{}, err
	}
	directory := filepath.Join(stateDir, "trash")
	info, err := os.Lstat(directory)
	if err != nil {
		return time.Time{}, rustIOError(err)
	}
	if info.Mode()&os.ModeSymlink != 0 {
		return time.Time{}, errors.New("trash directory must not be a symlink")
	}
	if err := EnsurePrivateDir(directory); err != nil {
		return time.Time{}, err
	}
	file, err := os.OpenFile(trashPath(stateDir, id), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return time.Time{}, rustIOError(err)
	}
	defer cleanup.Close(file)
	metadata, err := file.Stat()
	if err != nil {
		return time.Time{}, rustIOError(err)
	}
	if !metadata.Mode().IsRegular() {
		return time.Time{}, errors.New("trash entry is not a regular file")
	}
	if metadata.Mode().Perm()&0o077 != 0 {
		return time.Time{}, errors.New("trash entry permissions must be owner-only")
	}
	data, err := io.ReadAll(io.LimitReader(file, 1024))
	if err != nil {
		return time.Time{}, rustIOError(err)
	}
	var saved tombstone
	if err := protocol.Decode(data, &saved); err != nil {
		return time.Time{}, err
	}
	if saved.DeletedAt > math.MaxInt64 {
		return time.Time{}, errors.New("invalid deletion time")
	}
	return time.Unix(int64(saved.DeletedAt), 0), nil
}

func trashRestorable(stateDir, id string, now time.Time) bool {
	deleted, err := trashDeletedAt(stateDir, id)
	if err != nil {
		return false
	}
	if now.Before(deleted) {
		return true
	}
	return now.Sub(deleted) < trashRetention
}

func markTrash(stateDir, id string) error {
	if err := validateTrashID(id); err != nil {
		return err
	}
	directory := filepath.Join(stateDir, "trash")
	if info, err := os.Lstat(directory); err == nil && info.Mode()&os.ModeSymlink != 0 {
		return errors.New("trash directory must not be a symlink")
	}
	if err := EnsurePrivateDir(directory); err != nil {
		return err
	}
	temporary, err := os.CreateTemp(directory, ".tmp")
	if err != nil {
		return rustIOError(err)
	}
	temporaryPath := temporary.Name()
	discard := func() {
		cleanup.Close(temporary)
		_ = os.Remove(temporaryPath)
	}
	saved := tombstone{DeletedAt: uint64(time.Now().Unix())}
	data, err := protocol.Encode(saved)
	if err != nil {
		discard()
		return err
	}
	if _, err := temporary.Write(data); err != nil {
		discard()
		return rustIOError(err)
	}
	if err := temporary.Sync(); err != nil {
		discard()
		return rustIOError(err)
	}
	if err := temporary.Close(); err != nil {
		_ = os.Remove(temporaryPath)
		return rustIOError(err)
	}
	target := trashPath(stateDir, id)
	if err := os.Link(temporaryPath, target); err != nil {
		_ = os.Remove(temporaryPath)
		return rustIOError(err)
	}
	_ = os.Remove(temporaryPath)
	if err := syncDirectory(directory); err != nil {
		return err
	}
	return nil
}

func unmarkTrash(stateDir, id string) error {
	if err := validateTrashID(id); err != nil {
		return err
	}
	if err := os.Remove(trashPath(stateDir, id)); err != nil {
		return rustIOError(err)
	}
	if err := syncDirectory(filepath.Join(stateDir, "trash")); err != nil {
		return err
	}
	return nil
}

// DeleteIdleSession trashes an idle session without switching the active one.
func DeleteIdleSession(config *Config, id string) error {
	if err := validateTrashID(id); err != nil {
		return err
	}
	if config.ReadOnlyHost {
		return errors.New("read-only host inspection does not allow session deletion")
	}
	journal, err := OpenIdleJournal(SessionPath(config.StateDir, id))
	if err != nil {
		return err
	}
	if journal == nil {
		return errors.New("session is in use")
	}
	defer cleanup.Close(journal.file)
	header, err := journal.Header()
	if err != nil {
		return err
	}
	workspace, ok := recordString(header, "workspace")
	if !ok || workspace != config.Workspace {
		return errors.New("session belongs to another workspace")
	}
	return markTrash(config.StateDir, id)
}

// RestoreSession restores a trashed session without switching.
func RestoreSession(config *Config, id string) error {
	if err := validateTrashID(id); err != nil {
		return err
	}
	if config.ReadOnlyHost {
		return errors.New("read-only host inspection does not allow session restoration")
	}
	journal, err := OpenIdleJournal(SessionPath(config.StateDir, id))
	if err != nil {
		return err
	}
	if journal == nil {
		return errors.New("session is in use")
	}
	defer cleanup.Close(journal.file)
	header, err := journal.Header()
	if err != nil {
		return err
	}
	workspace, ok := recordString(header, "workspace")
	if !ok || workspace != config.Workspace {
		return errors.New("session belongs to another workspace")
	}
	if !trashRestorable(config.StateDir, id, time.Now()) {
		return errors.New("session is not in trash or its seven-day restore window has expired")
	}
	if err := journal.Touch(); err != nil {
		return err
	}
	return unmarkTrash(config.StateDir, id)
}

type lockedJournal struct {
	journal *IdleJournal
	size    uint64
}

func lockJournals(stateDir, id string, report *Report) ([]lockedJournal, bool, bool) {
	var journals []lockedJournal
	closeJournals := func() {
		for _, entry := range journals {
			if entry.journal.file != nil {
				cleanup.Close(entry.journal.file)
			}
		}
	}
	legacyJournal := false
	for _, directory := range SessionDirectories(stateDir) {
		path := filepath.Join(directory, id+".jsonl")
		journal, err := OpenIdleJournal(path)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				continue
			}
			closeJournals()
			report.Errors++
			return nil, false, false
		}
		if journal == nil {
			closeJournals()
			report.LiveSkipped++
			return nil, false, false
		}
		size := uint64(0)
		if info, err := os.Stat(path); err == nil {
			size = uint64(info.Size())
		}
		if directory == stateDir {
			legacyJournal = true
		}
		journals = append(journals, lockedJournal{journal, size})
	}
	return journals, legacyJournal, true
}

func purgeSession(stateDir, id string, deleted time.Time, report *Report) {
	journals, legacyJournal, ok := lockJournals(stateDir, id, report)
	if !ok {
		return
	}
	defer func() {
		for _, entry := range journals {
			if entry.journal.file != nil {
				cleanup.Close(entry.journal.file)
			}
		}
	}()
	if current, err := trashDeletedAt(stateDir, id); err != nil || !current.Equal(deleted) {
		return
	}
	failed := false
	for _, entry := range journals {
		if err := entry.journal.Delete(); err != nil {
			report.Errors++
			failed = true
		} else {
			report.BytesFreed = saturatingAdd(report.BytesFreed, entry.size)
		}
	}
	if failed {
		return
	}
	owned, ok := ownedPaths(stateDir, id, legacyJournal, report)
	if !ok {
		return
	}
	for _, path := range owned {
		bytes, err := removeOwned(path)
		if err != nil {
			report.Errors++
			failed = true
		} else {
			report.BytesFreed = saturatingAdd(report.BytesFreed, bytes)
		}
	}
	if !failed {
		if err := unmarkTrash(stateDir, id); err != nil {
			report.Errors++
		} else {
			report.SessionsDeleted++
		}
	}
}

func ownedPaths(stateDir, id string, legacyJournal bool, report *Report) ([]string, bool) {
	owned := []string{
		filepath.Join(SessionsDir(stateDir), id),
		filepath.Join(stateDir, "jobs", id),
		filepath.Join(stateDir, "goals", id+".json"),
		filepath.Join(ShellDir(stateDir), id),
	}
	legacyImages := filepath.Join(stateDir, id)
	info, err := os.Lstat(legacyImages)
	switch {
	case err == nil && info.Mode()&os.ModeSymlink == 0 && legacyJournal:
		owned = append(owned, legacyImages)
	case err != nil && errors.Is(err, os.ErrNotExist):
	default:
		report.Errors++
		return nil, false
	}
	return owned, true
}

func tombstoneID(path, keep string) (string, bool) {
	base := filepath.Base(path)
	if filepath.Ext(base) != ".json" {
		return "", false
	}
	id := strings.TrimSuffix(base, ".json")
	if validateTrashID(id) != nil || id == keep {
		return "", false
	}
	return id, true
}

func purgeTrash(stateDir string, keep *string, now time.Time, report *Report) {
	entries, err := os.ReadDir(filepath.Join(stateDir, "trash"))
	if err != nil {
		return
	}
	for index, entry := range entries {
		if index >= 10_000 {
			break
		}
		keepValue := ""
		if keep != nil {
			keepValue = *keep
		}
		id, ok := tombstoneID(entry.Name(), keepValue)
		if !ok {
			continue
		}
		deleted, err := trashDeletedAt(stateDir, id)
		if err != nil {
			report.Errors++
			continue
		}
		if !now.Before(deleted) && now.Sub(deleted) < trashRetention {
			continue
		}
		if now.Before(deleted) {
			continue
		}
		purgeSession(stateDir, id, deleted, report)
	}
}
