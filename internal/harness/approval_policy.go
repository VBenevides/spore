package harness

import (
	"encoding/json/v2"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

const maxApprovalModeBytes = 4096

// ApprovalModePath is the saved approval mode.
func ApprovalModePath(stateDir string) string { return filepath.Join(stateDir, "approval-policy.json") }

// LoadApprovalMode gives lax without a file and strict for any damaged file.
func LoadApprovalMode(stateDir string) policy.ApprovalMode {
	file, err := os.OpenFile(ApprovalModePath(stateDir), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if errors.Is(err, fs.ErrNotExist) {
		return policy.ApprovalLax
	}
	if err != nil {
		return policy.ApprovalStrict
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > maxApprovalModeBytes || info.Mode().Perm()&0o077 != 0 {
		return policy.ApprovalStrict
	}
	data, err := io.ReadAll(io.LimitReader(file, maxApprovalModeBytes+1))
	if err != nil || len(data) > maxApprovalModeBytes {
		return policy.ApprovalStrict
	}
	var saved struct {
		Mode string `json:"mode"`
	}
	if json.Unmarshal(data, &saved, json.RejectUnknownMembers(true)) != nil {
		return policy.ApprovalStrict
	}
	if mode, ok := policy.ParseApprovalMode(saved.Mode); ok {
		return mode
	}
	return policy.ApprovalStrict
}

// WriteApprovalMode replaces the mode file with mode 0600. A user choice must
// also remove the saved permission preset (settings store).
func WriteApprovalMode(stateDir string, mode policy.ApprovalMode) error {
	data, err := json.Marshal(struct {
		Mode policy.ApprovalMode `json:"mode"`
	}{mode}, json.Deterministic(true))
	if err != nil {
		return err
	}
	temporary, err := os.CreateTemp(stateDir, ".tmp*")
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
	if err := os.Rename(temporary.Name(), ApprovalModePath(stateDir)); err != nil {
		return err
	}
	dir, err := os.Open(stateDir)
	if err != nil {
		return err
	}
	defer cleanup.Close(dir)
	return dir.Sync()
}
