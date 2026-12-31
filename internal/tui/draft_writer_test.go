package tui

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestDraftSnapshotRebuildsOnlyOnEdit(t *testing.T) {
	var editor Editor
	if e := editor.InsertPaste("marker " + strings.Repeat("x", 2048)); e != nil {
		t.Fatal(e)
	}
	var snapshot DraftSnapshot
	revision := editor.Revision()
	first := snapshot.Text(&editor)
	if !strings.Contains(first, strings.Repeat("x", 2048)) {
		t.Fatal("paste not expanded")
	}
	editor.Left(false)
	editor.Right(false)
	if editor.Revision() != revision || snapshot.Text(&editor) != first {
		t.Fatal("caret movement rebuilt text")
	}
	snapshot.MarkSaved()
	if snapshot.Saved() != first {
		t.Fatal("saved text")
	}
	editor.Insert('!')
	edited := snapshot.Text(&editor)
	if edited == first || snapshot.Saved() == edited {
		t.Fatal("edit did not rebuild")
	}
	snapshot.MarkSaved()
	snapshot.Reset()
	if snapshot.Saved() != "" || !strings.HasSuffix(snapshot.Text(&editor), "!") {
		t.Fatal("reset")
	}
}

func TestDraftDebounceQuietAndMaxAge(t *testing.T) {
	var due DraftDebounce
	now := time.Unix(100, 0)
	check := func(text, saved string, at time.Time, want time.Duration) {
		t.Helper()
		got := due.Deadline(text, saved, at)
		if want < 0 {
			if got != nil {
				t.Fatalf("unexpected deadline %v", got)
			}
			return
		}
		if got == nil || got.Sub(at) != want {
			t.Fatalf("deadline %v, want %v", got, want)
		}
	}
	check("a", "", now, 200*time.Millisecond)
	check("ab", "", now.Add(150*time.Millisecond), 200*time.Millisecond)
	check("abc", "", now.Add(1950*time.Millisecond), 50*time.Millisecond)
	check("abc", "abc", now.Add(2*time.Second), -1)
	check("new", "abc", now.Add(3*time.Second), 200*time.Millisecond)
	due.Reset()
	check("x", "", now, 200*time.Millisecond)
}

func TestDraftWriterCoalescesAndClosesOnFailure(t *testing.T) {
	root := t.TempDir()
	memory := LoadPersistenceAt(root)
	memory.SetWorkspace(root)
	memory.SetSession("SessionAAA")
	started := make(chan struct{})
	release := make(chan struct{})
	first := true
	writer, e := newDraftWriterWith(memory, func(snapshot *Persistence) error {
		if first {
			first = false
			close(started)
			<-release
		}
		return snapshot.Save()
	})
	if e != nil {
		t.Fatal(e)
	}
	if e := writer.SaveDraft("old"); e != nil {
		t.Fatal(e)
	}
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("writer did not start")
	}
	for n := range 100 {
		if e := writer.SaveDraft("draft " + string(rune('a'+n%26))); e != nil {
			t.Fatal(e)
		}
	}
	writer.Remember("submitted")
	if e := writer.ClearDraft(); e != nil {
		t.Fatal(e)
	}
	if e := writer.Flush(time.Millisecond); e == nil {
		t.Fatal("flush did not time out")
	}
	close(release)
	if e := writer.Flush(2 * time.Second); e != nil {
		t.Fatal(e)
	}
	reloaded := LoadPersistenceAt(root)
	reloaded.SetWorkspace(root)
	if reloaded.Draft() != "" {
		t.Fatal("clear overwritten", reloaded.Draft())
	}
	if !reloaded.SetSession("SessionAAA") || len(reloaded.History()) != 1 || reloaded.History()[0] != "submitted" {
		t.Fatal("history", reloaded.History())
	}
	failed, e := newDraftWriterWith(Persistence{}, func(*Persistence) error { return os.ErrInvalid })
	if e != nil {
		t.Fatal(e)
	}
	if e := failed.SaveDraft("x"); e != nil {
		t.Fatal(e)
	}
	if e := failed.Flush(2 * time.Second); e == nil {
		t.Fatal("failed writer flush succeeded")
	}
	if !failed.TakeError() || failed.TakeError() {
		t.Fatal("error flag")
	}
	if e := failed.SaveDraft("y"); e == nil {
		t.Fatal("failed writer accepted a draft")
	}
	// Workspace snapshots keep both drafts.
	other := filepath.Join(root, "other")
	if e := os.Mkdir(other, 0o700); e != nil {
		t.Fatal(e)
	}
	both, _ := NewDraftWriter(LoadPersistenceAt(root))
	both.SetWorkspace(root)
	testutil.Check(t, both.SaveDraft("one"))
	both.SetWorkspace(other)
	testutil.Check(t, both.SaveDraft("two"))
	if e := both.Flush(2 * time.Second); e != nil {
		t.Fatal(e)
	}
	load := LoadPersistenceAt(root)
	if load.SetWorkspace(root) != "one" || load.SetWorkspace(other) != "two" {
		t.Fatal("workspace drafts")
	}
}
