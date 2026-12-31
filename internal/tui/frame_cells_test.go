package tui

import (
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/gdamore/tcell/v2"
	"github.com/rivo/uniseg"
)

// The frame buffer behaves as tcell.CellBuffer does, which the screen uses.
func TestFrameCellsMatchTheScreenCells(t *testing.T) {
	parts := []string{"", " ", "a", "~", "ab", "a\u0301", "a\u0301b", "界", "界a", "👩‍💻", "e\u200d", "\u0301", "\u0301a",
		"\r\n", "\n", "\t", "\x7f", "\x00", "─", "│x", "🇧🇷", "1️⃣", "\xff", "a\xff"}
	styles := []tcell.Style{
		tcell.StyleDefault,
		tcell.StyleDefault.Foreground(tcell.ColorRed).Background(tcell.ColorBlue).Bold(true),
		tcell.StyleDefault.Foreground(tcell.ColorNone),
		tcell.StyleDefault.Background(tcell.ColorNone).Reverse(true),
		tcell.StyleDefault.Foreground(tcell.ColorNone).Background(tcell.ColorNone),
	}
	var got frameBuffer
	var want tcell.CellBuffer
	got.resize(8, 3)
	want.Resize(8, 3)
	random := rand.New(rand.NewPCG(7, 11))
	compare := func(step int) {
		t.Helper()
		for y := -1; y <= got.height; y++ {
			for x := -1; x <= got.width; x++ {
				text, style, width := got.Get(x, y)
				other, otherStyle, otherWidth := want.Get(x, y)
				if text != other || style != otherStyle || width != otherWidth {
					t.Fatalf("step %d cell %d,%d: %q %v %d, want %q %v %d", step, x, y, text, style, width, other, otherStyle, otherWidth)
				}
				primary, combining, _, _ := got.GetContent(x, y)
				var otherPrimary rune
				var otherCombining []rune
				if runes := []rune(other); len(runes) > 0 {
					otherPrimary, otherCombining = runes[0], runes[1:]
				}
				if primary != otherPrimary || !slices.Equal(combining, otherCombining) {
					t.Fatalf("step %d content %d,%d: %q %q", step, x, y, primary, combining)
				}
			}
		}
	}
	for step := range 4000 {
		x, y := random.IntN(got.width+2)-1, random.IntN(got.height+2)-1
		text, style := parts[random.IntN(len(parts))], styles[random.IntN(len(styles))]
		if step%10 == 0 {
			got.SetContent(x, y, 'e', []rune{0x301}, style)
			want.Put(x, y, "e\u0301", style)
		}
		rest, width := got.Put(x, y, text, style)
		otherRest, otherWidth := want.Put(x, y, text, style)
		if rest != otherRest || width != otherWidth {
			t.Fatalf("step %d put %q: %q %d, want %q %d", step, text, rest, width, otherRest, otherWidth)
		}
		compare(step)
		if step%500 == 499 {
			w, h := 4+random.IntN(8), 1+random.IntN(4)
			got.resize(w, h)
			want.Resize(w, h)
			compare(step)
		}
	}
}

func BenchmarkKeyFrame(b *testing.B) {
	a, _ := countedApp(b, 120, 40)
	a.draw()
	i := 0
	for b.Loop() {
		i++
		a.editor.ReplaceRange(0, len([]rune(a.editor.Text())), "typed text "[:i%11+1])
		a.draw()
	}
}

// The short path for plain ASCII gives the width that segmentation gives.
func TestDisplayWidthOfPlainASCII(t *testing.T) {
	text := ""
	for c := byte(0x20); c <= 0x7e; c++ {
		text += string(rune(c))
	}
	for _, value := range []string{"", " ", text, "a b  c"} {
		width := 0
		for graphemes := uniseg.NewGraphemes(Sanitize(value)); graphemes.Next(); {
			width += graphemes.Width()
		}
		if got := DisplayWidth(value); got != width {
			t.Fatalf("%q: %d, want %d", value, got, width)
		}
	}
}
