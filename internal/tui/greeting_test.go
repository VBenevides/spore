package tui

import (
	"encoding/json/jsontext"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
	"github.com/gdamore/tcell/v2"
)

func greetingState(session string) *ClientState {
	state := &ClientState{Preferences: DefaultPreferences()}
	if session != "" {
		state.Snapshot = map[string]jsontext.Value{"session": jsontext.Value(`"` + session + `"`)}
	}
	return state
}

func withEnvUnset(t *testing.T, names ...string) {
	t.Helper()
	type saved struct {
		value string
		ok    bool
	}
	old := make(map[string]saved)
	for _, name := range names {
		value, ok := os.LookupEnv(name)
		old[name] = saved{value, ok}
		testutil.Check(t, os.Unsetenv(name))
	}
	t.Cleanup(func() {
		for _, name := range names {
			if entry := old[name]; entry.ok {
				testutil.Check(t, os.Setenv(name, entry.value))
			}
		}
	})
}

func TestGreetingPlacementNativeAndStacked(t *testing.T) {
	area := Rect{0, 0, 80, 24}
	layout := GreetingPlacementWithGraphics(area, true, true)
	if layout.Logo == nil || *layout.Logo != (Rect{0, 0, 16, 8}) {
		t.Fatal("native logo placement", layout.Logo)
	}
	if layout.Text != (Rect{19, 2, 61, 22}) {
		t.Fatal("native text placement", layout.Text)
	}
	half := GreetingPlacement(area, true)
	if half.Logo == nil || *half.Logo != (Rect{0, 0, 16, 7}) || half.Text != (Rect{19, 1, 61, 23}) {
		t.Fatal("half block placement", half)
	}
	stacked := GreetingPlacement(Rect{2, 3, 40, 20}, true)
	if stacked.Logo == nil || *stacked.Logo != (Rect{14, 3, 16, 7}) || stacked.Text != (Rect{2, 11, 40, 12}) {
		t.Fatal("stacked placement", stacked)
	}
	disabled := GreetingPlacement(area, false)
	if disabled.Logo != nil || disabled.Text != area {
		t.Fatal("disabled placement", disabled)
	}
	if layout := GreetingPlacementWithGraphics(Rect{0, 0, 80, 7}, true, true); layout.Logo != nil {
		t.Fatal("native logo too short", layout.Logo)
	}
}

func TestGreetingTranscriptLinesAndNativeReservation(t *testing.T) {
	state := greetingState("acorn-blue-coral-dawn-elm")
	lines := TranscriptNativeLines(state, 80, NativeTextIndent)
	if len(lines) != 9 || len(lines[0]) != 0 {
		t.Fatal("native row count", len(lines))
	}
	title := lines[1].Text()
	if !strings.HasPrefix(title, strings.Repeat(" ", 19)) || !strings.Contains(title, "Spore - v"+protocol.SporeVersion) {
		t.Fatal("native title", title)
	}
	if !strings.Contains(lines[2].Text(), "Session:") {
		t.Fatal("native session", lines[2].Text())
	}
	stacked := TranscriptNativeLines(state, 39, NativeTextIndent)
	if len(stacked) <= 9 {
		t.Fatal("narrow native fallback", len(stacked))
	}
	for index := 0; index < 9; index++ {
		if stacked[index].Text() != "" {
			t.Fatal("native fallback text above image", index)
		}
	}
	if !strings.Contains(stacked[9].Text(), "Spore - v"+protocol.SporeVersion) {
		t.Fatal("native fallback title", stacked[9].Text())
	}

	withEnvUnset(t, "SPORE_NO_IMAGES", "SPORE_ASCII", "NO_COLOR")
	state = greetingState("")
	lines = TranscriptLines(state, 80)
	joined := ""
	titleCount := 0
	for index, line := range lines {
		text := line.Text()
		joined += text
		titleCount += strings.Count(text, "Spore - v"+protocol.SporeVersion)
		if index == 0 && strings.Contains(text, "Spore - v"+protocol.SporeVersion) {
			t.Fatal("logo row zero carries greeting text", text)
		}
		if index == 1 && !strings.Contains(text, "Spore - v"+protocol.SporeVersion) {
			t.Fatal("greeting text missing beside logo row one", text)
		}
	}
	if titleCount != 1 {
		t.Fatal("greeting title count", titleCount)
	}
	if !strings.Contains(joined, "▀") || !strings.Contains(joined, "Session: initializing...") {
		t.Fatal("logo greeting content", joined)
	}
	textLines := TranscriptTextLines(state, 20)
	if len(textLines) == 0 || !strings.Contains(textLines[0].Text(), "Spore - v") {
		t.Fatal("text greeting", textLines)
	}
	if len(textLines[len(textLines)-1]) != 0 {
		t.Fatal("text greeting trailing blank")
	}
}

func TestGreetingFirstPageAndNativeArea(t *testing.T) {
	state := greetingState("session")
	if !GreetingFirstPage(state) {
		t.Fatal("nil page should be first")
	}
	state.Pages = &Pager{Index: uintPointer(0), Total: 2}
	if !GreetingFirstPage(state) {
		t.Fatal("unconfirmed zero page")
	}
	state.Pages.Offset = 24_000
	if GreetingFirstPage(state) {
		t.Fatal("offset page one")
	}
	state.Pages.Offset = 0
	state.Pages.Index = uintPointer(1)
	if GreetingFirstPage(state) {
		t.Fatal("later page")
	}
	state.Pages.Index = nil
	state.Pages.Total = 3
	if GreetingFirstPage(state) {
		t.Fatal("unconfirmed multi page")
	}
	theme := NewTheme(ColorTrueColor, false)
	area := Rect{2, 3, 80, 24}
	native := TranscriptNativeWithTheme(area, state, true, true, theme)
	if native != nil {
		t.Fatal("native greeting on later page", native)
	}
	state.Pages = NewPager()
	native = TranscriptNativeWithTheme(area, state, true, true, theme)
	if native == nil || *native != (Rect{2, 3, 16, 8}) {
		t.Fatal("native greeting rect", native)
	}
	if native := TranscriptNativeWithTheme(Rect{0, 0, 15, 8}, state, true, true, theme); native != nil {
		t.Fatal("narrow native greeting", native)
	}
	if native := TranscriptNativeWithTheme(area, state, false, true, theme); native != nil {
		t.Fatal("unrequested native greeting", native)
	}
	if native := TranscriptNativeWithTheme(area, state, true, false, theme); native != nil {
		t.Fatal("scrolled native greeting", native)
	}
}

func TestGreetingTranscriptionAndDraw(t *testing.T) {
	state := greetingState("session")
	state.Pages = NewPager()
	theme := NewTheme(ColorTrueColor, false)
	if err := state.Pages.LoadFrom([]byte(`{"index":0,"text":"hello","offset":0,"total":1}`), false, nil); err != nil {
		t.Fatal(err)
	}
	screen := tcell.NewSimulationScreen("UTF-8")
	if err := screen.Init(); err != nil {
		t.Fatal(err)
	}
	defer screen.Fini()
	area := Rect{0, 0, 80, 24}
	screen.SetSize(area.Width, area.Height)
	canvas := Canvas{screen}
	logo := DrawGreetingWithGraphicsTheme(canvas, area, state, true, theme)
	if logo == nil || *logo != (Rect{0, 0, 16, 8}) {
		t.Fatal("native draw logo", logo)
	}
	rows := screenTextRows(screen, area)
	text := strings.Join(rows, "\n")
	if !strings.Contains(text, "Spore - v"+protocol.SporeVersion) || !strings.Contains(text, "Session: session") ||
		!strings.Contains(text, "/ commands") || !strings.Contains(text, "What would you like to work on?") {
		t.Fatal("greeting draw content", rows)
	}
	if !strings.HasPrefix(rows[2], strings.Repeat(" ", 19)+"Spore - v") {
		t.Fatal("native greeting row", rows[2])
	}
	titleRow := -1
	for index, row := range rows {
		if strings.Contains(row, "Spore - v") {
			titleRow = index
		}
	}
	if titleRow != 2 {
		t.Fatal("greeting starts beside image row", titleRow)
	}
	promptRow := -1
	for index, row := range rows {
		if strings.Contains(row, "What would you like") {
			promptRow = index
		}
	}
	if promptRow != 9 {
		t.Fatal("prompt row", promptRow)
	}
	if strings.Contains(text, "▀") || strings.Contains(text, "▄") {
		t.Fatal("native greeting duplicated half-block logo")
	}

	screen.Clear()
	canvas = Canvas{screen}
	logo = DrawGreetingWithGraphicsTheme(canvas, area, state, false, theme)
	if logo != nil {
		t.Fatal("half block draw returned native logo", logo)
	}
	rows = screenTextRows(screen, area)
	joined := strings.Join(rows, "\n")
	if !strings.Contains(joined, "▀") && !strings.Contains(joined, "▄") {
		t.Fatal("half block greeting missing", rows)
	}
	// Columns, not bytes: each half block takes three bytes.
	if before, _, found := strings.Cut(rows[1], "Spore - v"); !found || len([]rune(before)) != 19 {
		t.Fatal("half block greeting row", rows[1])
	}

	// Colors disabled remove the half-block logo and native placement.
	plainTheme := NewTheme(ColorNone, false)
	screen.Clear()
	canvas = Canvas{screen}
	logo = DrawGreetingWithGraphicsTheme(canvas, area, greetingState("plain"), true, plainTheme)
	if logo != nil {
		t.Fatal("colorless native logo", logo)
	}
	rows = screenTextRows(screen, area)
	plainText := strings.Join(rows, "\n")
	if strings.Contains(plainText, "▀") || strings.Contains(plainText, "▄") {
		t.Fatal("colorless greeting had logo")
	}
	if !strings.Contains(rows[0], "Spore - v"+protocol.SporeVersion) {
		t.Fatal("colorless greeting row", rows[0])
	}
}

func TestGreetingFaintPixelsBlendIntoTheCanvas(t *testing.T) {
	canvas := RGB{6, 12, 16}
	for _, item := range []struct {
		channels [3]uint32
		alpha    uint32
		want     RGB
	}{
		{[3]uint32{0, 220 * 24, 180 * 24}, 24, RGB{5, 31, 31}},
		{[3]uint32{}, 0, canvas},
		{[3]uint32{0, 220 * 255, 180 * 255}, 255, RGB{0, 220, 180}},
	} {
		if got := compositeGreeting(item.channels, item.alpha, canvas); got != item.want {
			t.Fatal(item.alpha, got, item.want)
		}
	}
}

func screenTextRows(screen tcell.SimulationScreen, area Rect) []string {
	rows := make([]string, area.Height)
	for y := 0; y < area.Height; y++ {
		var row strings.Builder
		for x := 0; x < area.Width; x++ {
			text, _, _ := screen.Get(area.X+x, area.Y+y)
			if text == "" {
				text = " "
			}
			row.WriteString(text)
		}
		rows[y] = row.String()
	}
	return rows
}
