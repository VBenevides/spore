package harness

import (
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestAttachmentCacheScopesPathsAndTracksFileIdentity(t *testing.T) {
	first := promptFixture(t)
	second := promptFixture(t)
	timestamp := time.Unix(1000, 0)
	paths := []string{filepath.Join(first.Workspace, "a.png"), filepath.Join(second.Workspace, "a.png")}
	for i, path := range paths {
		payload := []byte("\x89PNG\r\n\x1a\nfirst")
		if i == 1 {
			payload = []byte("\x89PNG\r\n\x1a\nother")
		}
		if err := os.WriteFile(path, payload, 0600); err != nil {
			t.Fatal(err)
		}
		if err := os.Chtimes(path, timestamp, timestamp); err != nil {
			t.Fatal(err)
		}
	}
	cache := NewAttachmentCache()
	a, err := cache.Load(&first, "s", "a.png")
	if err != nil {
		t.Fatal(err)
	}
	*a.Source = "mutated"
	again, err := cache.Load(&first, "s", "a.png")
	if err != nil || *again.Source != "a.png" {
		t.Fatal("cached source aliases caller")
	}
	b, err := cache.Load(&second, "s", "a.png")
	if err != nil {
		t.Fatal(err)
	}
	if a.Data == b.Data {
		t.Fatal("cache crossed workspaces")
	}
	// Replacing a file with the same size and mtime must not reuse its decode.
	replacement := paths[0] + ".new"
	if err := os.WriteFile(replacement, []byte("\x89PNG\r\n\x1a\nthird"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chtimes(replacement, timestamp, timestamp); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(replacement, paths[0]); err != nil {
		t.Fatal(err)
	}
	changed, err := cache.Load(&first, "s", "a.png")
	if err != nil {
		t.Fatal(err)
	}
	if changed.Data == a.Data {
		t.Fatal("same-size replacement kept stale data")
	}
}

func TestAttachmentCacheRevalidatesSessionDirectories(t *testing.T) {
	config := promptFixture(t)
	images := filepath.Join(config.SessionsDir(), "s", "images")
	if err := os.MkdirAll(images, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(images, "a.png"), []byte("\x89PNG\r\n\x1a\n"), 0600); err != nil {
		t.Fatal(err)
	}
	cache := NewAttachmentCache()
	label := SessionImagePrefix + "s/a.png"
	if _, err := cache.Load(&config, "s", label); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(images, 0755); err != nil {
		t.Fatal(err)
	}
	if _, err := cache.Load(&config, "s", label); err == nil {
		t.Fatal("cached image bypassed private-directory check")
	}
}
