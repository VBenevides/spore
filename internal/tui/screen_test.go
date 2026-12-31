package tui

import (
	"strings"
	"testing"
	"unicode"

	"github.com/gdamore/tcell/v2"
)

func TestSanitizeMatchesRustControls(t *testing.T) {
	input := "\x1b[31mred\x1b[0m\a\r\n\t\u2028\u2029\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069safe"
	if got := Sanitize(input); got != "[31mred[0m\n\tsafe" {
		t.Fatalf("%q", got)
	}
	for r := rune(0); r < 256; r++ {
		out := Sanitize(string(r))
		if unicode.IsControl(r) && r != '\n' && r != '\t' && out != "" {
			t.Fatalf("kept %U", r)
		}
	}
}
func TestClipLineGraphemes(t *testing.T) {
	for _, v := range []struct {
		text string
		cols int
		want string
	}{{"試abc", 1, ""}, {"試abc", 2, "試"}, {"éx", 1, "é"}, {"👩‍💻x", 2, "👩‍💻"}, {"🇧🇷x", 2, "🇧🇷"}, {"🙂x", 1, ""}, {"a\tb", 4, "a   "}, {"hello\nworld", 30, "hello"}, {"x", 0, ""}, {"x", -1, ""}} {
		if got := ClipLine(v.text, v.cols); got != v.want {
			t.Fatalf("%q %d: %q != %q", v.text, v.cols, got, v.want)
		}
	}
}
func TestCanvasWideJoinedCellsAndResize(t *testing.T) {
	s := tcell.NewSimulationScreen("UTF-8")
	if e := s.Init(); e != nil {
		t.Fatal(e)
	}
	defer s.Fini()
	c := Canvas{s}
	for _, size := range [][2]int{{120, 35}, {80, 24}, {1, 1}, {0, 0}, {60, 20}} {
		s.SetSize(size[0], size[1])
		c.Clear(c.Bounds(), tcell.StyleDefault)
		c.Line(Rect{0, 0, size[0], 1}, "試é👩‍💻🙂", tcell.StyleDefault)
		s.Show()
	}
	_, _, w := s.Get(0, 0)
	if w != 2 {
		t.Fatal(w)
	}
	text, _, w := s.Get(2, 0)
	if text != "e\u0301" || w != 1 {
		t.Fatal(text, w)
	}
	_, _, w = s.Get(3, 0)
	if w != 2 {
		t.Fatal("joined emoji width", w)
	}
	c.Line(Rect{-1, 1, 4, 1}, "試x", tcell.StyleDefault)
	text, _, _ = s.Get(1, 1)
	if text != "x" {
		t.Fatal("left-clipped wide character", text)
	}
	c.Line(Rect{0, -1, 4, 2}, "offscreen", tcell.StyleDefault)
}
func TestCanvasDoesNotInterpretTerminalText(t *testing.T) {
	s := tcell.NewSimulationScreen("UTF-8")
	if e := s.Init(); e != nil {
		t.Fatal(e)
	}
	defer s.Fini()
	s.SetSize(80, 5)
	c := Canvas{s}
	c.Line(Rect{0, 0, 80, 1}, "\x1b]52;c;SECRET\a\x1b[2J\u202etext", tcell.StyleDefault)
	cells, _, _ := s.GetContents()
	for _, cell := range cells {
		for _, r := range cell.Runes {
			if unicode.IsControl(r) || r == 0x202e {
				t.Fatalf("control in terminal cells %U", r)
			}
		}
	}
}
func TestLargeLineClipsWithoutRetainingPaste(t *testing.T) {
	text := strings.Repeat("🙂", 1_000_000)
	if got := ClipLine(text, 80); DisplayWidth(got) != 80 || len(got) != 40*4 {
		t.Fatal(len(got))
	}
}
func FuzzClipLine(f *testing.F) {
	for _, s := range []string{"abc", "é", "👩‍💻", "\x1b]52;x\a", "\u202e"} {
		f.Add(s, 40)
	}
	f.Fuzz(func(t *testing.T, s string, w int) {
		w = w % 1000
		if w < 0 {
			w = -w
		}
		got := ClipLine(s, w)
		if DisplayWidth(got) > w {
			t.Fatalf("clipped width %d > %d", DisplayWidth(got), w)
		}
	})
}
