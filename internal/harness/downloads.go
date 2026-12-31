// The download folder: one private directory for safe downloads.
package harness

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

// Download folder constants.
const (
	DownloadsWorkspaceDirectory = ".agent-work/downloads"
	DownloadsStateDirectory     = "downloads"
	DownloadsMaxAgeHours        = 48
)

// DownloadDir resolves the download folder. An existing workspace folder wins.
func DownloadDir(workspace, stateDir string) string {
	workspaceFolder := filepath.Join(workspace, DownloadsWorkspaceDirectory)
	if info, err := os.Stat(workspaceFolder); err == nil && info.IsDir() {
		return workspaceFolder
	}
	return filepath.Join(stateDir, DownloadsStateDirectory)
}

// PrepareDownloadDir creates the folder owner-only or validates an existing one.
func PrepareDownloadDir(folder string) error {
	info, err := os.Lstat(folder)
	switch {
	case err == nil && info.Mode()&os.ModeSymlink != 0:
		return fmt.Errorf("download folder %s is a symlink", folder)
	case err == nil && info.IsDir():
		return nil
	case err == nil:
		return fmt.Errorf("download folder %s is not a directory", folder)
	case errors.Is(err, os.ErrNotExist):
		return os.MkdirAll(folder, 0o700)
	default:
		return err
	}
}

// PruneDownloadsAt removes files older than 48 hours relative to now.
func PruneDownloadsAt(folder string, now time.Time) (int, error) {
	entries, err := os.ReadDir(folder)
	if err != nil {
		return 0, nil
	}
	maxAge := time.Duration(DownloadsMaxAgeHours) * time.Hour
	removed := 0
	for _, entry := range entries {
		info, err := entry.Info()
		if err != nil || !info.Mode().IsRegular() {
			continue
		}
		age := now.Sub(info.ModTime())
		if age > maxAge {
			if os.Remove(filepath.Join(folder, entry.Name())) == nil {
				removed++
			}
		}
	}
	return removed, nil
}

// PruneDownloads prunes with the current clock.
func PruneDownloads(folder string) (int, error) {
	return PruneDownloadsAt(folder, time.Now())
}
