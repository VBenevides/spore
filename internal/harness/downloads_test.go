package harness

import (
	"os"
	"strings"
	"testing"
	"time"
)

func TestDownloadFolderChecks(t *testing.T) {
	root := t.TempDir()
	folder := root + "/state/downloads"
	must(t, PrepareDownloadDir(folder))
	info, err := os.Stat(folder)
	if err != nil || !info.IsDir() || info.Mode().Perm() != 0o700 {
		t.Fatal(info, err)
	}
	must(t, os.Remove(folder))
	outside := root + "/outside"
	must(t, os.Mkdir(outside, 0o700))
	must(t, os.Symlink(outside, folder))
	if err := PrepareDownloadDir(folder); err == nil || !strings.Contains(err.Error(), "symlink") {
		t.Fatal(err)
	}
	must(t, os.WriteFile(root+"/file", []byte("not a folder"), 0o600))
	if err := PrepareDownloadDir(root + "/file"); err == nil || !strings.Contains(err.Error(), "not a directory") {
		t.Fatal(err)
	}
}

func TestDownloadPruneAndResolve(t *testing.T) {
	folder := t.TempDir()
	for _, name := range []string{"/old.tgz", "/fresh.tgz"} {
		must(t, os.WriteFile(folder+name, []byte("data"), 0o600))
	}
	later := time.Now().Add(3*24*time.Hour + time.Minute)
	if removed, err := PruneDownloadsAt(folder, later); err != nil || removed != 2 {
		t.Fatal(removed, err)
	}
	must(t, os.WriteFile(folder+"/fresh.tgz", []byte("data"), 0o600))
	if removed, err := PruneDownloadsAt(folder, time.Now()); err != nil || removed != 0 {
		t.Fatal(removed, err)
	}
	if _, err := os.Stat(folder + "/fresh.tgz"); err != nil {
		t.Fatal(err)
	}
	if removed, err := PruneDownloadsAt(folder+"/absent", time.Now()); err != nil || removed != 0 {
		t.Fatal(removed, err)
	}

	workspace, state := t.TempDir(), t.TempDir()
	if got := DownloadDir(workspace, state); got != state+"/"+DownloadsStateDirectory {
		t.Fatal(got)
	}
	must(t, os.MkdirAll(workspace+"/"+DownloadsWorkspaceDirectory, 0o700))
	if got := DownloadDir(workspace, state); got != workspace+"/"+DownloadsWorkspaceDirectory {
		t.Fatal(got)
	}
}
