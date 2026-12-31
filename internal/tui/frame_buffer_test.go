package tui

import (
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"
	"unicode"

	"github.com/gdamore/tcell/v2"
	"github.com/rivo/uniseg"
)

// writeCounter records the cells that a draw changes on the screen.
type writeCounter struct {
	tcell.SimulationScreen
	writes *int
}

func (s writeCounter) Put(x, y int, text string, style tcell.Style) (string, int) {
	*s.writes++
	return s.SimulationScreen.Put(x, y, text, style)
}

func countedApp(t testing.TB, width, height int) (*app, *int) {
	t.Helper()
	a := newApp(writeCounter{viewportScreen(t, width, height).Screen.(tcell.SimulationScreen), new(int)}, nil, nil)
	a.size = Rect{Width: width, Height: height}
	return a, a.canvas.Screen.(writeCounter).writes
}

// shownCells describes each cell of the screen with its style.
func shownCells(a *app) string {
	var cells strings.Builder
	bounds := a.canvas.Bounds()
	for y := range bounds.Height {
		for x := range bounds.Width {
			text, style, width := a.canvas.Screen.Get(x, y)
			fmt.Fprintf(&cells, "%d,%d %q %d %v\n", x, y, text, width, style)
		}
	}
	return cells.String()
}

// An unchanged frame writes no cell, and one key writes a few cells.
func TestDrawWritesOnlyChangedCells(t *testing.T) {
	a, writes := countedApp(t, 100, 30)
	a.draw()
	if *writes == 0 {
		t.Fatal("first frame wrote nothing")
	}
	*writes = 0
	a.draw()
	if *writes != 0 {
		t.Fatalf("unchanged frame wrote %d cells", *writes)
	}
	a.event(tcell.NewEventKey(tcell.KeyRune, 'q', tcell.ModNone))
	a.draw()
	if *writes == 0 || *writes > 100 {
		t.Fatalf("one key wrote %d cells", *writes)
	}
}

// Wide characters, combining marks and emoji leave the same cells as a frame
// that starts from an empty screen.
func TestChangedCellsMatchAFullFrame(t *testing.T) {
	a, _ := countedApp(t, 100, 30)
	a.draw()
	for _, text := range []string{"界界界", "abc", "e\u0301 👩‍💻 x", "界a界", ""} {
		a.editor.ReplaceRange(0, len([]rune(a.editor.Text())), text)
		a.draw()
		fresh, _ := countedApp(t, 100, 30)
		fresh.editor.ReplaceRange(0, 0, text)
		fresh.draw()
		if got, want := shownCells(a), shownCells(fresh); got != want {
			t.Fatalf("%q: got\n%s\nwant\n%s", text, got, want)
		}
	}
}

func TestDrawFillsANewSize(t *testing.T) {
	a, _ := countedApp(t, 100, 30)
	a.draw()
	for _, size := range []Rect{{Width: 60, Height: 20}, {Width: 120, Height: 40}} {
		a.canvas.Screen.(writeCounter).SetSize(size.Width, size.Height)
		a.event(tcell.NewEventResize(size.Width, size.Height))
		a.draw()
		fresh, _ := countedApp(t, size.Width, size.Height)
		fresh.draw()
		if got, want := shownCells(a), shownCells(fresh); got != want {
			t.Fatalf("%v: got\n%s\nwant\n%s", size, got, want)
		}
	}
}

func TestNearest256MatchesAFullSearch(t *testing.T) {
	levels := [6]int{0, 95, 135, 175, 215, 255}
	search := func(r, g, b int) uint8 {
		best, distance := 0, 1<<30
		for index := 16; index <= 255; index++ {
			x, y, z := 8+10*(index-232), 8+10*(index-232), 8+10*(index-232)
			if index < 232 {
				n := index - 16
				x, y, z = levels[n/36], levels[n/6%6], levels[n%6]
			}
			if next := (r-x)*(r-x) + (g-y)*(g-y) + (b-z)*(b-z); next < distance {
				best, distance = index, next
			}
		}
		return uint8(best)
	}
	// The values include each midpoint between two levels.
	values := []int{0, 1, 3, 8, 13, 47, 48, 95, 114, 115, 116, 128, 155, 195, 234, 235, 236, 238, 254, 255}
	for _, r := range values {
		for _, g := range values {
			for _, b := range values {
				if got, want := nearest256(uint8(r), uint8(g), uint8(b)), search(r, g, b); got != want {
					t.Fatal(r, g, b, got, want)
				}
			}
		}
	}
}

// The ASCII path splits a span as grapheme segmentation does.
func TestStyledCellsASCII(t *testing.T) {
	for _, text := range []string{"", "plain text 123 ~!", "tab\tand\r\nbreak", "e\u0301 界 👩‍💻", "a\u0301"} {
		var want []string
		graphemes := uniseg.NewGraphemes(text)
		for graphemes.Next() {
			if strings.IndexFunc(graphemes.Str(), unicode.IsControl) < 0 {
				want = append(want, fmt.Sprintf("%s:%d", graphemes.Str(), graphemes.Width()))
			}
		}
		var got []string
		for _, cell := range styledCells(ViewLine{{text, tcell.StyleDefault}}) {
			got = append(got, fmt.Sprintf("%s:%d", cell.symbol, cell.width))
		}
		if !slices.Equal(got, want) {
			t.Fatalf("%q: got %q want %q", text, got, want)
		}
	}
}

// Queued keys keep their order and share one frame.
func TestQueuedKeysShareOneFrame(t *testing.T) {
	c := startFrames(t)
	c.idle()
	gate := make(chan struct{})
	c.screen.mu.Lock()
	c.screen.block = gate
	c.screen.mu.Unlock()
	before := c.screen.count()
	// The first key blocks its frame, so the other keys wait in the queue.
	for _, key := range "abcdefgh" {
		if err := c.screen.PostEvent(tcell.NewEventKey(tcell.KeyRune, key, tcell.ModNone)); err != nil {
			t.Fatal(err)
		}
	}
	time.Sleep(50 * time.Millisecond)
	close(gate)
	c.screen.shown(t, "abcdefgh")
	c.idle()
	if frames := c.screen.count() - before; frames > 3 {
		t.Fatalf("eight queued keys drew %d frames", frames)
	}
}

// A screen that shrinks and grows back between two frames loses cells without a
// new size. The resize event makes the next frame send them again.
func TestDrawRestoresCellsLostByAResize(t *testing.T) {
	a, _ := countedApp(t, 100, 30)
	a.draw()
	want := shownCells(a)
	screen := a.canvas.Screen.(writeCounter)
	for _, size := range []Rect{{Width: 40, Height: 10}, {Width: 100, Height: 30}} {
		screen.SetSize(size.Width, size.Height)
	}
	a.event(tcell.NewEventResize(100, 30))
	a.draw()
	if got := shownCells(a); got != want {
		t.Fatalf("got\n%s\nwant\n%s", got, want)
	}
}
