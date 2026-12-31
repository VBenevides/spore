package harness

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestAttachmentPolicyAndSessionOwnership(t *testing.T) {
	config := promptFixture(t)
	png := []byte("\x89PNG\r\n\x1a\nfixture")
	path := filepath.Join(config.Workspace, "image.png")
	if err := os.WriteFile(path, png, 0600); err != nil {
		t.Fatal(err)
	}
	part, err := LoadAttachment(&config, "s", "image.png")
	if err != nil {
		t.Fatal(err)
	}
	if part.Source == nil || *part.Source != "image.png" {
		t.Fatal(part.Source)
	}
	// A valid image remains blocked when its path matches a hard denial.
	denied := filepath.Join(config.Workspace, ".env.private.png")
	if err := os.WriteFile(denied, png, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadAttachment(&config, "s", ".env.private.png"); err == nil || !strings.Contains(err.Error(), "permanently denied") {
		t.Fatalf("hard denial lost: %v", err)
	}
	for _, input := range []string{"../image.png", " image.png", "image.png\x00", SessionImagePrefix + "other/a.png"} {
		if _, err := LoadAttachment(&config, "s", input); err == nil {
			t.Fatalf("accepted %q", input)
		}
	}
	images := filepath.Join(config.SessionsDir(), "s", "images")
	if err := os.MkdirAll(images, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(images, "a.png"), png, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadAttachment(&config, "s", SessionImagePrefix+"s/a.png"); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(images, 0755); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadAttachment(&config, "s", SessionImagePrefix+"s/a.png"); err == nil {
		t.Fatal("public session image directory accepted")
	}
}

func TestAttachmentCacheReloadAndCleanup(t *testing.T) {
	config := promptFixture(t)
	path := filepath.Join(config.Workspace, "image.png")
	if err := os.WriteFile(path, []byte("\x89PNG\r\n\x1a\nfirst"), 0600); err != nil {
		t.Fatal(err)
	}
	cache := NewAttachmentCache()
	first, err := cache.Load(&config, "s", "image.png")
	if err != nil {
		t.Fatal(err)
	}
	if cache.Len() != 1 || cache.BytesUsed() == 0 {
		t.Fatal("cache accounting")
	}
	if err := os.WriteFile(path, []byte("\x89PNG\r\n\x1a\nlonger second"), 0600); err != nil {
		t.Fatal(err)
	}
	second, err := cache.Load(&config, "s", "image.png")
	if err != nil {
		t.Fatal(err)
	}
	if first.Data == second.Data {
		t.Fatal("stale cache")
	}
	cache.Clear()
	if !cache.IsEmpty() || cache.BytesUsed() != 0 {
		t.Fatal("cache clear")
	}
	images := filepath.Join(config.SessionsDir(), "s", "images")
	if err := os.MkdirAll(images, 0700); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(images, "a.png")
	if err := os.WriteFile(file, []byte("\x89PNG\r\n\x1a\n"), 0600); err != nil {
		t.Fatal(err)
	}
	if got := PruneSessionImages(config.SessionsDir()); got != 0 {
		t.Fatal(got)
	}
	// File changes invalidate the memo even when the directory is unchanged.
	old := time.Now().Add(-4 * 24 * time.Hour)
	if err := os.Chtimes(file, old, old); err != nil {
		t.Fatal(err)
	}
	if got := PruneSessionImages(config.SessionsDir()); got != 1 {
		t.Fatalf("removed %d", got)
	}
	if _, err := os.Lstat(file); !os.IsNotExist(err) {
		t.Fatal("expired file retained")
	}
}
