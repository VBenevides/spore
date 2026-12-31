package tui

import (
	"strings"
	"testing"

	"github.com/rivo/uniseg"
)

func TestComposerWrapping(t *testing.T) {
	for _, token := range []string{"é", "界", "é", "👩‍💻", "❤️"} {
		text := strings.Repeat(token, 2000)
		for _, width := range []int{0, 1, 2, 8, 116} {
			rows := WrapComposer(text, width)
			if strings.Join(rows, "") != text {
				t.Fatal("lost graphemes", token, width)
			}
			if width >= 2 {
				for _, row := range rows {
					if uniseg.StringWidth(row) > width {
						t.Fatal("overflow", token, width)
					}
				}
			}
		}
	}
	if rows := WrapComposer("abc def", 4); len(rows) != 2 || rows[0] != "abc " || rows[1] != "def" {
		t.Fatal(rows)
	}
	if c := CaretPosition("abcd", 4); c != (Caret{1, 0}) {
		t.Fatal(c)
	}
	if rows := WrapComposer("a\n", 4); len(rows) != 2 || rows[1] != "" {
		t.Fatal(rows)
	}
	if rows := WrapComposer("a\tb", 8); len(rows) != 1 || rows[0] != "a   b" {
		t.Fatal(rows)
	}
	if rows := WrapComposer("\x1b[31m\u202eé", 20); strings.ContainsAny(strings.Join(rows, ""), "\x1b\u202e") {
		t.Fatal(rows)
	}
}
func TestComposerCacheAndVisualMotion(t *testing.T) {
	var e Editor
	_ = e.InsertPaste("abc\ndef")
	rows := e.WrappedInput(4)
	revision := e.Revision()
	e.Left(false)
	if e.Revision() != revision || e.WrappedInput(4) != rows {
		t.Fatal("cursor movement rebuilt rows")
	}
	e.Insert('x')
	if e.WrappedInput(4) == rows {
		t.Fatal("mutation did not invalidate layout")
	}
	if c := e.WrappedCaret(4); c != CaretPosition(e.BeforeCursor(), 4) {
		t.Fatal(c)
	}
	e.Undo()
	e.Redo()
	e.Clear()
	e.RestoreDraft("new")
	if r := e.WrappedInput(4).Rows; len(r) != 1 || r[0] != "new" {
		t.Fatal(r)
	}
	e.WrappedInput(5)
	e.WrappedInput(6)
	if len(e.layoutCache.layouts) != 2 {
		t.Fatal("unbounded layout cache")
	}
	e.Clear()
	typeEditor(&e, "abcdef")
	e.MoveTo(4, false)
	e.HomeVisual(3, false)
	if e.Cursor() != 3 {
		t.Fatal(e.Cursor())
	}
	e.EndVisual(3, false)
	if e.Cursor() != 6 {
		t.Fatal(e.Cursor())
	}
	e.MoveTo(1, false)
	e.EndVisual(3, true)
	if text, ok := e.SelectedText(); !ok || text != "b" {
		t.Fatal(text, ok)
	}
	e.Clear()
	typeEditor(&e, "x")
	e.KillWordLeft()
	e.WrappedInput(4)
	e.Yank()
	if e.WrappedInput(4).Rows[0] != "x" {
		t.Fatal("yank left stale rows")
	}
}
func FuzzComposerWrapping(f *testing.F) {
	f.Add("é 👩‍💻\t中\n", uint8(2))
	f.Add("a\n", uint8(0))
	f.Fuzz(func(t *testing.T, text string, width uint8) {
		if len(text) > 8192 {
			return
		}
		rows := WrapComposer(text, int(width))
		lines := strings.Split(Sanitize(text), "\n")
		var expanded strings.Builder
		for _, line := range lines {
			expanded.WriteString(expandComposerTabs(line))
		}
		if strings.Join(rows, "") != expanded.String() {
			t.Fatal("lost or duplicated text")
		}
		c := CaretPosition(text, int(width))
		if c.Row < 0 || c.Column < 0 || c.Column >= max(1, int(width)) {
			t.Fatal(c)
		}
	})
}
func BenchmarkComposerLayoutCached(b *testing.B) {
	var e Editor
	typeEditor(&e, strings.Repeat("é 👩‍💻 word ", 4000))
	e.WrappedInput(116)
	b.ResetTimer()
	for b.Loop() {
		e.WrappedInput(116)
		e.WrappedCaret(116)
	}
}
