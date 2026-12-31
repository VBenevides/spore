package tui

import (
	"fmt"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func viewportScreen(t testing.TB, width, height int) Canvas {
	t.Helper()
	screen := tcell.NewSimulationScreen("UTF-8")
	if err := screen.Init(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(screen.Fini)
	screen.SetSize(width, height)
	return Canvas{screen}
}

func drawViewport(t testing.TB, canvas Canvas, state *ClientState, frame TranscriptFrame) []string {
	t.Helper()
	// ContentRows reads the current theme, so the frame must use it too.
	theme := CurrentTheme(true)
	canvas.Clear(canvas.Bounds(), theme.Canvas())
	state.DrawTranscript(canvas, frame, theme)
	return screenTextRows(canvas.Screen.(tcell.SimulationScreen), canvas.Bounds())
}

func longState(blocks int) *ClientState {
	state := greetingState("session")
	for i := range blocks {
		state.View.Push("tool", fmt.Sprintf("TOOL bash $ echo %d\nline %d", i, i))
		state.View.Push("assistant", fmt.Sprintf("[doc](https://x.test/%d)", i))
	}
	return state
}

func TestViewportEmptyTranscript(t *testing.T) {
	canvas := viewportScreen(t, 80, 24)
	state := greetingState("session")
	text := strings.Join(drawViewport(t, canvas, state, TranscriptFrame{Area: canvas.Bounds()}), "\n")
	if !strings.Contains(text, "What would you like to work on?") || state.TranscriptMaxScroll != 0 {
		t.Fatal(text, state.TranscriptMaxScroll)
	}
}

func TestViewportShowsTheBottomAndScrollsBack(t *testing.T) {
	canvas := viewportScreen(t, 60, 12)
	state := longState(40)
	area := canvas.Bounds()
	rows := drawViewport(t, canvas, state, TranscriptFrame{Area: area})
	if !strings.Contains(strings.Join(rows, "\n"), "x.test/39") || state.TranscriptMaxScroll == 0 {
		t.Fatal(rows)
	}
	bottom := int(state.TranscriptMaxScroll)
	state.TranscriptScroll = 30
	rows = drawViewport(t, canvas, state, TranscriptFrame{Area: area})
	if strings.Contains(strings.Join(rows, "\n"), "x.test/39") || state.TranscriptViewRows != bottom-30 {
		t.Fatal(rows, state.TranscriptViewRows, bottom)
	}
	// New rows must not move a reader who has an anchor.
	anchor := uint16(1)
	state.TranscriptAnchor = &anchor
	before := state.TranscriptViewRows
	state.View.Push("assistant", "new text")
	drawViewport(t, canvas, state, TranscriptFrame{Area: area})
	if state.TranscriptViewRows != before {
		t.Fatal("reader moved", before, state.TranscriptViewRows)
	}
}

func TestViewportHitsLinksAndPanels(t *testing.T) {
	canvas := viewportScreen(t, 60, 20)
	state := longState(3)
	area := canvas.Bounds()
	drawViewport(t, canvas, state, TranscriptFrame{Area: area})
	hits := state.Blocks.Hits()
	if len(hits) == 0 || len(state.LinkHits) != 3 {
		t.Fatal(hits, state.LinkHits)
	}
	link := state.LinkHits[0]
	if target, ok := state.LinkTargetAt(link.Rect.X, link.Rect.Y); !ok || target != "https://x.test/0" {
		t.Fatal(target, ok)
	}
	// A panel over the link removes its target.
	drawViewport(t, canvas, state, TranscriptFrame{Area: area, Panels: []Rect{area}})
	if len(state.LinkHits) != 0 {
		t.Fatal(state.LinkHits)
	}
	// The block background fills the row after the text.
	_, style, _ := canvas.Screen.Get(59, hits[0].Rect.Y)
	_, background, _ := style.Decompose()
	if background != CurrentTheme(true).Color(TokenToolBlock) {
		t.Fatal("background", background)
	}
}

func TestViewportCopyRowsMatchTheFrame(t *testing.T) {
	canvas := viewportScreen(t, 30, 40)
	state := greetingState("session")
	state.View.Push("assistant", strings.Repeat("word ", 20)+"\n| a | b |\n|---|---|\n| "+strings.Repeat("long ", 12)+"| x |")
	rows := drawViewport(t, canvas, state, TranscriptFrame{Area: canvas.Bounds()})
	copied, wraps, ok := state.ContentRows(0, 39)
	if !ok || len(copied) == 0 {
		t.Fatal("no rows")
	}
	for i, line := range copied {
		if strings.TrimRight(line.Text(), " ") != strings.TrimRight(rows[i], " ") {
			t.Fatal(i, line.Text(), rows[i])
		}
	}
	if len(wraps.Lines) == 0 || len(wraps.Tables) != 1 {
		t.Fatal(wraps)
	}
	if _, _, ok := (&ClientState{}).ContentRows(0, 1); ok {
		t.Fatal("copy without a frame")
	}
}

func TestViewportSmallAreasDoNotPanic(t *testing.T) {
	state := longState(2)
	state.View.Push("user", "界🙂\t[a](b)")
	for width := range 6 {
		for height := range 4 {
			canvas := viewportScreen(t, width, height)
			drawViewport(t, canvas, state, TranscriptFrame{Area: canvas.Bounds(), ScrollBack: 65535})
		}
	}
}

func TestViewportCachesStayBounded(t *testing.T) {
	canvas := viewportScreen(t, 80, 24)
	state := longState(200)
	state.transcriptWindow = 400
	for i := range 3 {
		state.TranscriptScroll = uint16(i * 300)
		drawViewport(t, canvas, state, TranscriptFrame{Area: canvas.Bounds()})
	}
	cache := state.Blocks.cache
	if len(cache.rendered) > MaxBlockOverrides/2 || cache.bytes > renderCacheBytes || len(cache.layouts) == 0 {
		t.Fatal(len(cache.rendered), cache.bytes, len(cache.layouts))
	}
}

func BenchmarkViewportWarmFrame(b *testing.B) {
	canvas := viewportScreen(b, 120, 50)
	state := longState(TranscriptWindow)
	for b.Loop() {
		drawViewport(b, canvas, state, TranscriptFrame{Area: canvas.Bounds()})
	}
}
