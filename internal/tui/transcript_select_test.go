package tui

import (
	"context"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func selectionApp(t *testing.T) (*app, *[]string) {
	t.Helper()
	a, _ := readyApp(t)
	copied := &[]string{}
	a.desktop = func(_ context.Context, input, _ string, _ ...string) error {
		*copied = append(*copied, input)
		return nil
	}
	a.state.Submitted("alpha beta", nil)
	a.draw()
	return a, copied
}

// findText returns the screen cell of the first occurrence of text.
func findText(t *testing.T, a *app, text string) (int, int) {
	t.Helper()
	for y, line := range strings.Split(a.text(), "\n") {
		if before, _, found := strings.Cut(line, text); found {
			return DisplayWidth(before), y
		}
	}
	t.Fatal("not on screen:", text, a.text())
	return 0, 0
}

func mouseAt(a *app, x, y int, buttons tcell.ButtonMask) {
	a.event(tcell.NewEventMouse(x, y, buttons, tcell.ModNone))
}

func TestSelectionText(t *testing.T) {
	grid := func(lines ...string) [][]string {
		var rows [][]string
		for _, line := range lines {
			rows = append(rows, lineCells(PlainViewLine(line, tcell.StyleDefault), 12))
		}
		return rows
	}
	whole := CellPoint{11, 9}
	for _, test := range []struct {
		name       string
		rows       [][]string
		start, end CellPoint
		wraps      Wraps
		want       string
	}{
		{"rail and blank row", grid("▎ one", "▎", "▎   two"), CellPoint{}, whole, Wraps{}, "one\n\n  two"},
		{"reversed", grid("abcdef"), CellPoint{3, 0}, CellPoint{1, 0}, Wraps{}, "bcd"},
		{"wrapped", grid("▎ long ", "▎ word"), CellPoint{}, whole, Wraps{Lines: map[int]int{0: 7}}, "long word"},
		{"wide", grid("a界b"), CellPoint{}, whole, Wraps{}, "a界b"},
		{"borders", grid("│ text │"), CellPoint{}, whole, Wraps{}, " text"},
		{"blank", grid("", ""), CellPoint{}, whole, Wraps{}, ""},
		{"table", grid("| ab | c |", "| de |   |"), CellPoint{}, whole,
			Wraps{Tables: map[int][][][2]int{0: {{{2, 2}, {7, 1}}, {{2, 2}, {7, 1}}}}}, "| abde | c |"},
		{"table border after the gutter", grid("█ | a |", "█ | b |"), CellPoint{2, 0}, whole, Wraps{}, "| a |\n| b |"},
		{"ascii gutter before a table", grid("| | a |"), CellPoint{}, whole, Wraps{}, "| a |"},
		{"gutter space", grid("█ text"), CellPoint{1, 0}, whole, Wraps{}, "text"},
		{"lone border after the gutter", grid("█ |"), CellPoint{2, 0}, whole, Wraps{}, "|"},
	} {
		if got := selectionText(test.rows, test.start, test.end, test.wraps); got != test.want {
			t.Errorf("%s: %q, want %q", test.name, got, test.want)
		}
	}
}

func TestTranscriptDragCopies(t *testing.T) {
	a, copied := selectionApp(t)
	x, y := findText(t, a, "alpha beta")
	mouseAt(a, x, y, tcell.Button1)
	mouseAt(a, x+4, y, tcell.Button1)
	mouseAt(a, x+4, y, tcell.ButtonNone)
	if len(*copied) != 1 || (*copied)[0] != "alpha" || !a.state.TranscriptFocused {
		t.Fatal(*copied, a.state.TranscriptFocused)
	}
	// A plain key drops the highlight and reaches the composer.
	a.typeText("z")
	if a.state.TranscriptSelection != nil || a.state.TranscriptFocused || a.editor.Text() != "z" {
		t.Fatal(a.editor.Text())
	}
	// A click selects nothing and copies nothing.
	mouseAt(a, x, y, tcell.Button1)
	mouseAt(a, x, y, tcell.ButtonNone)
	if len(*copied) != 1 || a.state.TranscriptSelection != nil {
		t.Fatal(*copied)
	}
}

// A fence under a list item gives its code without the indentation of the list.
func TestCopyIndentedFence(t *testing.T) {
	a, copied := selectionApp(t)
	entry := a.state.View.Entries[len(a.state.View.Entries)-1]
	entry.Role, entry.Turn = "assistant", nil
	entry.Text = "1. Build:\n\n   ```sh\n   cd /tmp\n     make\n\n ls\n   done\n   ```"
	a.state.View.Entries = append(a.state.View.Entries, entry)
	a.draw()
	x, y := findText(t, a, "cd /tmp")
	endX, endY := findText(t, a, "done")
	mouseAt(a, x, y, tcell.Button1)
	mouseAt(a, endX+3, endY, tcell.Button1)
	mouseAt(a, endX+3, endY, tcell.ButtonNone)
	want := "cd /tmp\n  make\n\nls\ndone"
	if len(*copied) != 1 || (*copied)[0] != want {
		t.Fatalf("%q, want %q", *copied, want)
	}
}

func TestTranscriptKeys(t *testing.T) {
	a, copied := selectionApp(t)
	x, y := findText(t, a, "alpha beta")
	mouseAt(a, x, y, tcell.Button1)
	mouseAt(a, x, y, tcell.ButtonNone)
	a.typeText("vllll")
	a.draw()
	_, style, _ := a.canvas.Screen.Get(x+2, y)
	if style != CurrentTheme(a.state.Preferences.Colors).Selection() {
		t.Fatal("selection is not painted")
	}
	a.typeText("y")
	if len(*copied) != 1 || (*copied)[0] != "alpha" || a.state.TranscriptSelection != nil || a.editor.Text() != "" {
		t.Fatal(*copied, a.editor.Text())
	}
	a.press(tcell.KeyEsc, tcell.ModNone)
	if a.state.TranscriptFocused {
		t.Fatal("Esc keeps the output focus")
	}
	a.press(tcell.KeyUp, tcell.ModCtrl|tcell.ModAlt)
	if !a.state.TranscriptFocused {
		t.Fatal("output not focused")
	}
	a.press(tcell.KeyDown, tcell.ModCtrl|tcell.ModAlt)
	if a.state.TranscriptFocused {
		t.Fatal("composer not focused")
	}
}

func TestCopyShortcut(t *testing.T) {
	a, copied := selectionApp(t)
	a.key(CharKey('C', KeyModCtrl))
	if !strings.Contains(strings.Join(a.state.Notes, "\n"), "Select text before copying.") {
		t.Fatal(strings.Join(a.state.Notes, "\n"))
	}
	a.typeText("draft")
	a.press(tcell.KeyHome, tcell.ModShift)
	a.key(CharKey('y', KeyModCtrl))
	if len(*copied) != 1 || (*copied)[0] != "draft" || a.editor.Text() != "draft" {
		t.Fatal(*copied, a.editor.Text())
	}
}

func TestProxyPanelSelection(t *testing.T) {
	a, copied := selectionApp(t)
	a.state.ProxyStatus = []byte(`{"view":"status"}`)
	a.draw()
	x, y := findText(t, a, "API proxy status")
	mouseAt(a, x, y, tcell.Button1)
	mouseAt(a, x+2, y, tcell.Button1)
	mouseAt(a, x+2, y, tcell.ButtonNone)
	if len(*copied) != 1 || (*copied)[0] != "API" {
		t.Fatal(*copied)
	}
	a.press(tcell.KeyEsc, tcell.ModNone)
	if a.state.Selection != nil || a.state.ProxyStatus == nil {
		t.Fatal("Esc must drop the highlight first")
	}
}
