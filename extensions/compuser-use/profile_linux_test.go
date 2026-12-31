//go:build linux

package computeruse

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"testing"
)

func profileFixture(t *testing.T) (*ProfileStore, string) {
	t.Helper()
	path := t.TempDir()
	if err := os.Chmod(path, 0o700); err != nil {
		t.Fatal(err)
	}
	root, failure := OpenPrivateDirectory(path)
	if failure != nil {
		t.Fatal(failure)
	}
	t.Cleanup(func() { _ = root.Close() })
	store, failure := NewProfileStore(root)
	if failure != nil {
		t.Fatal(failure)
	}
	return store, path
}

func openFixture(t *testing.T, store *ProfileStore, id string) *ProfileLease {
	t.Helper()
	lease, failure := store.Open(id)
	if failure != nil {
		t.Fatal(failure)
	}
	t.Cleanup(lease.Close)
	return lease
}

func TestProfileE1CreateIsExplicitEmptyAndPrivate(t *testing.T) {
	store, path := profileFixture(t)
	_, failure := store.Open("work")
	wantCode(t, failure, TargetChanged)
	if _, err := os.Lstat(filepath.Join(path, "work.profile")); !os.IsNotExist(err) {
		t.Fatal("open created a profile", err)
	}
	if failure := store.Create("work"); failure != nil {
		t.Fatal(failure)
	}
	info, err := os.Stat(filepath.Join(path, "work.profile"))
	entries, readErr := os.ReadDir(openFixture(t, store, "work").Path())
	if err != nil || readErr != nil || info.Mode().Perm() != 0o700 || len(entries) != 0 {
		t.Fatal(info, entries, err, readErr)
	}
}

func TestProfileE5E9OneOwnerAndNoRestoredLease(t *testing.T) {
	store, _ := profileFixture(t)
	if failure := store.Create("work"); failure != nil {
		t.Fatal(failure)
	}
	first := openFixture(t, store, "work")
	_, failure := store.Open("work")
	wantCode(t, failure, InputBusy)
	wantCode(t, store.Delete("work"), InputBusy)
	var restored ProfileLease
	if json.Unmarshal([]byte(`{}`), &restored) == nil || restored.Path() != "" {
		t.Fatal("restored a lease")
	}
	first.Close()
	first.Close()
	if first.Path() != "" {
		t.Fatal("closed lease kept a path")
	}
	openFixture(t, store, "work")
}

func TestProfileE6UnsafeProfilesArePreserved(t *testing.T) {
	store, path := profileFixture(t)
	file, loose := filepath.Join(path, "file.profile"), filepath.Join(path, "loose.profile")
	if err := os.WriteFile(file, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(loose, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(loose, 0o755); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"file", "loose"} {
		_, failure := store.Open(id)
		wantCode(t, failure, PermissionDenied)
		wantCode(t, store.Delete(id), PermissionDenied)
		wantCode(t, store.Create(id), InvalidRequest)
		if _, err := os.Lstat(filepath.Join(path, id+".profile")); err != nil {
			t.Fatal("profile removed", id, err)
		}
	}
}

func TestProfileE7RejectsPathsAndSymlinks(t *testing.T) {
	store, path := profileFixture(t)
	for _, id := range []string{"", ".", "..", "../x", "a/b", "/home/user/.config/chromium", string(make([]byte, 65))} {
		_, failure := store.Open(id)
		wantCode(t, failure, InvalidRequest)
		wantCode(t, store.Create(id), InvalidRequest)
		wantCode(t, store.Delete(id), InvalidRequest)
	}
	personal := t.TempDir()
	if err := os.Symlink(personal, filepath.Join(path, "link.profile")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(personal, "target"), filepath.Join(path, "lock.lock")); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"link", "lock"} {
		_, failure := store.Open(id)
		wantCode(t, failure, PermissionDenied)
		wantCode(t, store.Delete(id), PermissionDenied)
	}
	if entries, err := os.ReadDir(personal); err != nil || len(entries) != 0 {
		t.Fatal("symlink was followed", entries, err)
	}
}

func TestProfileE8DeleteChangesOnlyTheSelectedProfile(t *testing.T) {
	store, _ := profileFixture(t)
	outside := filepath.Join(t.TempDir(), "keep")
	if err := os.WriteFile(outside, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"one", "two"} {
		if failure := store.Create(id); failure != nil {
			t.Fatal(failure)
		}
	}
	lease := openFixture(t, store, "one")
	if err := os.Symlink(outside, filepath.Join(lease.Path(), "link")); err != nil {
		t.Fatal(err)
	}
	lease.Close()
	if failure := store.Delete("one"); failure != nil {
		t.Fatal(failure)
	}
	_, failure := store.Open("one")
	wantCode(t, failure, TargetChanged)
	openFixture(t, store, "two")
	if data, err := os.ReadFile(outside); err != nil || string(data) != "keep" {
		t.Fatal("delete left its scope", err)
	}
}
