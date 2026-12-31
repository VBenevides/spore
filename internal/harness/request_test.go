package harness

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
)

func TestDetachedRequestBoundaries(t *testing.T) {
	for input, want := range map[string]RequestKind{"Add a picker": RequestFeature, "Fix crash": RequestBug, "not working anymore": RequestBug, "errorless operation": RequestFeature, "BUG: cannot open": RequestBug} {
		if got := DetectRequestKind(input); got != want {
			t.Errorf("%s: %s", input, got)
		}
	}
	for input, want := range map[string]string{"Add New Picker": "add-new-picker", "héllo 世界 ok": "h-llo-ok", "!!!": "", strings.Repeat("a", 100): strings.Repeat("a", 64)} {
		if got := Slug(input); got != want {
			t.Errorf("slug %q: %q", input, got)
		}
	}
	history := []models.Message{}
	for i := 0; i < 30; i++ {
		history = append(history, models.UserMessage(strings.Repeat("x", 1500)))
	}
	recent := RecentContext(history)
	if len(recent) != 16 {
		t.Fatalf("recent budget: %d", len(recent))
	}
	recent[0].Text = "changed"
	if history[14].Text == "changed" {
		t.Fatal("recent context aliases message slice")
	}
	if len(RecentContext([]models.Message{models.UserMessage(strings.Repeat("x", MaxContextBytes+1))})) != 0 {
		t.Fatal("oversized message retained")
	}
}

func TestRequestTitleAndPrivateCollisionWrites(t *testing.T) {
	for input, want := range map[string]string{"# Bug report: Broken picker": "Broken picker", "> Spore version: 0.1.5\n\n## Title\nNew picker": "New picker", "<!-- comment -->\nTitle:   Add   picker": "Add picker"} {
		got := ExtractTitle(input)
		if got == nil || *got != want {
			t.Errorf("title %q: %v", input, got)
		}
	}
	state := filepath.Join(t.TempDir(), "state")
	now := time.Date(2026, 10, 10, 12, 34, 0, 0, time.UTC)
	first, err := writeDocumentAt(state, now, RequestBug, "../../../picker", "first")
	if err != nil {
		t.Fatal(err)
	}
	second, err := writeDocumentAt(state, now, RequestBug, "../../../picker", "second")
	if err != nil {
		t.Fatal(err)
	}
	if filepath.Dir(first) != RequestsDir(state) || !strings.HasSuffix(second, "-2.md") {
		t.Fatal("unsafe or colliding filename")
	}
	info, err := os.Stat(first)
	if err != nil || info.Mode().Perm() != 0600 {
		t.Fatal("document is not private")
	}
	data, err := os.ReadFile(first)
	if err != nil || string(data) != "first" {
		t.Fatal("existing request overwritten")
	}
	outside := filepath.Join(t.TempDir(), "outside")
	if err := os.Mkdir(outside, 0700); err != nil {
		t.Fatal(err)
	}
	linked := filepath.Join(t.TempDir(), "state")
	if err := os.Mkdir(linked, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, RequestsDir(linked)); err != nil {
		t.Fatal(err)
	}
	if _, err := WriteDocument(linked, RequestFeature, "title", "body"); err == nil {
		t.Fatal("symlinked request directory accepted")
	}
}
