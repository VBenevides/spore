package tui

import (
	"strings"
	"testing"
	"unicode/utf8"
)

func typeEditor(e *Editor, text string) {
	for _, c := range text {
		e.Insert(c)
	}
}
func TestEditorEditingAndHistory(t *testing.T) {
	var e Editor
	typeEditor(&e, "one_two, café\n中 🐈")
	e.WordLeft(false)
	if e.BeforeCursor() != "one_two, café\n" {
		t.Fatal(e.BeforeCursor())
	}
	e.WordLeft(false)
	if e.BeforeCursor() != "one_two, " {
		t.Fatal(e.BeforeCursor())
	}
	e.WordLeft(true)
	if s, ok := e.SelectedText(); !ok || s != "one_two, " {
		t.Fatal(s, ok)
	}
	e.Insert('x')
	if !strings.HasPrefix(e.Text(), "xcafé") {
		t.Fatal(e.Text())
	}
	if !e.Undo() || !strings.HasPrefix(e.Text(), "one_two, ") {
		t.Fatal(e.Text())
	}
	if !e.Redo() {
		t.Fatal("redo")
	}
	e.BufferEnd(false)
	e.KillToLineStart()
	if e.KillText() != "中 🐈" {
		t.Fatal(e.KillText())
	}
	revision := e.BufferRevision()
	e.Yank()
	if e.BufferRevision() <= revision || !strings.HasSuffix(e.Text(), "中 🐈") {
		t.Fatal(e.Text())
	}
	e.Clear()
	typeEditor(&e, "a\nlonger\nc")
	e.MoveTo(1, false)
	e.Down(false)
	if e.Cursor() != 3 {
		t.Fatal(e.Cursor())
	}
	e.Down(false)
	if e.Cursor() != 10 {
		t.Fatal(e.Cursor())
	}
	e.Clear()
	e.LoadHistory([]string{"first", "first", "second"})
	typeEditor(&e, "draft")
	e.PreviousHistory()
	if e.Text() != "second" {
		t.Fatal(e.Text())
	}
	e.PreviousHistory()
	if e.Text() != "first" {
		t.Fatal(e.Text())
	}
	e.NextHistory()
	e.NextHistory()
	if e.Text() != "draft" {
		t.Fatal(e.Text())
	}
	e.PreviousHistory()
	e.LoadHistory([]string{"another session"})
	if e.Text() != "draft" {
		t.Fatal("history change did not restore draft")
	}
}
func TestEditorPastesSelectionAndBounds(t *testing.T) {
	var e Editor
	a := strings.Repeat("a ", 600)
	b := strings.Repeat("b ", 600)
	if err := e.InsertPaste(a); err != nil {
		t.Fatal(err)
	}
	e.Insert(' ')
	if err := e.InsertPaste(b); err != nil {
		t.Fatal(err)
	}
	if e.ExpandedText() != a+" "+b {
		t.Fatal("identical markers lost payload order")
	}
	e.SelectAll()
	if text, ok := e.SelectedText(); !ok || text != a+" "+b {
		t.Fatal("copy did not expand markers")
	}
	if err := e.InsertPaste("new\r\ntext\r"); err != nil {
		t.Fatal(err)
	}
	if e.Text() != "new\ntext\n" {
		t.Fatal(e.Text())
	}
	e.Undo()
	if e.ExpandedText() != a+" "+b {
		t.Fatal("undo lost paste payload")
	}
	e.Clear()
	typeEditor(&e, "abc")
	e.SelectAll()
	before := e.Text()
	if err := e.InsertPaste(strings.Repeat("z", pasteBudget+1)); err == nil || e.Text() != before || !e.HasSelection() {
		t.Fatal("oversized paste was not atomic")
	}
	if err := e.InsertPaste(string([]byte{255})); err == nil {
		t.Fatal("invalid UTF-8 paste")
	}
	e.Clear()
	typeEditor(&e, strings.Repeat("x", EditCapacity))
	e.Insert('z')
	if len(e.buffer) != EditCapacity {
		t.Fatal(len(e.buffer))
	}
	if err := e.InsertPaste(a); err == nil {
		t.Fatal("marker silently truncated")
	}
	e.SelectAll()
	if err := e.InsertPaste(a); err != nil {
		t.Fatal(err)
	}
	if e.ExpandedText() != a {
		t.Fatal("selected capacity not reclaimed")
	}
	e.Clear()
	typeEditor(&e, "a")
	e.InsertAttachmentMarker(1)
	e.InsertAttachmentMarker(2)
	if e.Text() != "a [Image 1] [Image 2] " {
		t.Fatal(e.Text())
	}
	e.Clear()
	e.RestoreDraft(strings.Repeat("界", 40000))
	if !utf8.ValidString(e.Text()) || len(e.Text()) > 32*1024 {
		t.Fatal("unbounded draft")
	}
}
func TestEditorUndoAndHistoryBounds(t *testing.T) {
	var e Editor
	for i := 0; i < 100; i++ {
		e.Insert('x')
		e.Backspace()
	}
	count := 0
	for e.Undo() {
		count++
	}
	if count != undoLimit {
		t.Fatal(count)
	}
	entries := make([]string, 1000)
	for i := range entries {
		entries[i] = strings.Repeat(string(rune('a'+i%20)), 16*1024)
	}
	e.LoadHistory(entries)
	total := 0
	for _, text := range e.history {
		total += len(text)
	}
	if len(e.history) > 100 || total > 128*1024 {
		t.Fatal(len(e.history), total)
	}
}
func FuzzEditor(f *testing.F) {
	f.Add([]byte("abc界\n[emoji]🧑‍🚀"))
	f.Add([]byte{255, 0, 10, 20, 40, 80, 90, 255})
	f.Fuzz(func(t *testing.T, data []byte) {
		if len(data) > 2048 {
			return
		}
		var e Editor
		for i, c := range data {
			switch c % 20 {
			case 0:
				e.Insert(rune(c))
			case 1:
				e.Backspace()
			case 2:
				e.Delete()
			case 3:
				e.Left(c&32 != 0)
			case 4:
				e.Right(c&32 != 0)
			case 5:
				e.WordLeft(c&32 != 0)
			case 6:
				e.WordRight(c&32 != 0)
			case 7:
				e.Up(c&32 != 0)
			case 8:
				e.Down(c&32 != 0)
			case 9:
				e.SelectAll()
			case 10:
				e.KillWordLeft()
			case 11:
				e.KillWordRight()
			case 12:
				e.Yank()
			case 13:
				e.Undo()
			case 14:
				e.Redo()
			case 15:
				e.Remember()
				e.PreviousHistory()
			case 16:
				e.NextHistory()
			case 17:
				_ = e.InsertPaste(string([]rune{'界', '\r', '\n', rune(c)}))
			case 18:
				e.ReplaceRange(int(c), i%80, "🐈")
			case 19:
				e.Home(false)
				e.KillToLineEnd()
			}
			if e.cursor < 0 || e.cursor > len(e.buffer) || len(e.buffer) > EditCapacity || !utf8.ValidString(e.Text()) || !utf8.ValidString(e.ExpandedText()) {
				t.Fatalf("invalid editor at %d", i)
			}
			if a, b, ok := e.Selection(); ok && (a < 0 || b > len(e.buffer) || a >= b) {
				t.Fatal("invalid selection")
			}
			if len(e.undo) > undoLimit || len(e.redo) > undoLimit {
				t.Fatal("unbounded undo")
			}
		}
	})
}
