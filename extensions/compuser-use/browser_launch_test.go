package computeruse

import (
	"crypto/sha256"
	"os"
	"path/filepath"
	"testing"
)

func TestBrowserLaunchE1E2E5(t *testing.T) {
	path := filepath.Join(t.TempDir(), "helper")
	content := []byte("#!/bin/false\n")
	wantCode(t, CheckBrowserLaunch(BrowserLaunch{Executable: path}), Unsupported)
	if err := os.WriteFile(path, content, 0o700); err != nil {
		t.Fatal(err)
	}
	launch := BrowserLaunch{Executable: path, Digest: sha256.Sum256(content)}
	if err := CheckBrowserLaunch(launch); err != nil {
		t.Fatal(err)
	}
	headed := launch
	headed.Headed = true
	wantCode(t, CheckBrowserLaunch(headed), PermissionDenied)
	if err := os.WriteFile(path, []byte("changed"), 0o700); err != nil {
		t.Fatal(err)
	}
	wantCode(t, CheckBrowserLaunch(launch), PermissionDenied)
}
