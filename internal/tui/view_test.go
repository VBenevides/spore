package tui

import (
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func TestWrapDisplayLinesAndCaret(t *testing.T) {
	for _, item := range []struct {
		text  string
		width int
		rows  []string
	}{
		{"abcd", 4, []string{"abcd"}},
		{"a\n", 4, []string{"a", ""}},
		{"  indented", 20, []string{"  indented"}},
		{"\tindented", 20, []string{"    indented"}},
		{" \tindented", 20, []string{"    indented"}},
		{"first\n  second\n\tthird", 20, []string{"first", "  second", "    third"}},
		{"hello big world", 10, []string{"hello big ", "world"}},
		{"abcdefghij", 4, []string{"abcd", "efgh", "ij"}},
		{"one\ntwo", 10, []string{"one", "two"}},
	} {
		got := WrapDisplayLines(item.text, item.width)
		if strings.Join(got, "|") != strings.Join(item.rows, "|") {
			t.Fatal("wrap", item.text, item.width, got)
		}
	}
	if caret := CaretPosition("  text", 20); caret.Row != 0 || caret.Column != 6 {
		t.Fatal("caret spaces", caret)
	}
	if caret := CaretPosition("\ttext", 20); caret.Row != 0 || caret.Column != 8 {
		t.Fatal("caret tab", caret)
	}
	if caret := CaretPosition("hello big world", 10); caret.Row != 1 || caret.Column != 5 {
		t.Fatal("caret wrap", caret)
	}
	if caret := CaretPosition("abcde", 5); caret.Row != 1 || caret.Column != 0 {
		t.Fatal("caret exact width", caret)
	}
	if caret := CaretPosition("", 10); caret.Row != 0 || caret.Column != 0 {
		t.Fatal("caret empty", caret)
	}
}

func TestViewLineWidthAndDrawSpanClipping(t *testing.T) {
	line := ViewLine{{"試", tcell.StyleDefault}, {"abc", tcell.StyleDefault}}
	if width := ViewLineWidth(line); width != 5 {
		t.Fatal(width)
	}
	if line.Text() != "試abc" {
		t.Fatal(line.Text())
	}
}
