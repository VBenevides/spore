package tui

import (
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/gdamore/tcell/v2"
)

func (a *app) stream(t *testing.T, sequence int, event, data string) {
	t.Helper()
	a.receive(t, fmt.Sprintf(`{"method":"event","params":{"sequence":%d,"turn_id":"t","event":"%s"%s}}`, sequence, event, data))
}

const mixedText = "界界 e\u0301 👩‍💻 🇧🇷 end"

// E1: wide, combined and joined characters keep their columns.
func TestAppKeepsWideColumns(t *testing.T) {
	a, _ := testApp(t)
	a.stream(t, 1, "turn_started", "")
	a.stream(t, 2, "text_delta", `,"data":{"text":"`+mixedText+`"}`)
	a.draw()
	screen := a.canvas.Screen.(tcell.SimulationScreen)
	cells, width, _ := screen.GetContents()
	for index, cell := range cells {
		if string(cell.Runes) != "界" {
			continue
		}
		// Two wide cells, a space, one combined cell, a space, the joined emoji.
		row := cells[index-index%width : index-index%width+width]
		at := index % width
		for offset, want := range map[int]string{2: "界", 5: "e\u0301", 7: "👩‍💻", 10: "🇧🇷", 13: "e"} {
			if got := string(row[at+offset].Runes); got != want {
				t.Errorf("column %d: %q want %q", offset, got, want)
			}
		}
		return
	}
	t.Fatal(a.text())
}

// E2: very small windows and resizes during a stream do not panic.
func TestAppSurvivesSmallWindows(t *testing.T) {
	a, _ := readyApp(t)
	screen := a.canvas.Screen.(tcell.SimulationScreen)
	a.stream(t, 1, "turn_started", "")
	sizes := [][2]int{{0, 0}, {1, 1}, {2, 2}, {4, 3}, {10, 4}, {20, 6}, {200, 2}, {3, 60}, {80, 24}}
	panels := []string{"", "/help", "/settings", "/jobs", "/model", "/stats"}
	sequence := 1
	for _, panel := range panels {
		if panel != "" {
			a.enter(panel)
		}
		for _, size := range sizes {
			sequence++
			a.stream(t, sequence, "text_delta", `,"data":{"text":"`+mixedText+`\n| a | b |\n|---|---|\n| 1 | 2 |\n"}`)
			screen.SetSize(size[0], size[1])
			a.event(tcell.NewEventResize(size[0], size[1]))
			a.draw()
			a.event(tcell.NewEventMouse(size[0]-1, size[1]-1, tcell.Button1, tcell.ModNone))
			a.event(tcell.NewEventMouse(0, 0, tcell.ButtonNone, tcell.ModNone))
			a.event(tcell.NewEventMouse(0, 0, tcell.WheelUp, tcell.ModNone))
			a.press(tcell.KeyDown, tcell.ModNone)
			a.draw()
		}
		for range 3 {
			a.press(tcell.KeyEsc, tcell.ModNone)
		}
	}
}

// E4: text from a model or a tool cannot control the terminal.
func TestAppStripsTerminalControls(t *testing.T) {
	a, _ := testApp(t)
	attack := `\u001b]52;c;ZXZpbA==\u0007 \u001b[2J \u009b31m \u001bP q \u001b\\ \r \b \u202e safe`
	a.stream(t, 1, "turn_started", "")
	a.stream(t, 2, "reasoning_delta", `,"data":{"text":"`+attack+`"}`)
	a.stream(t, 3, "text_delta", `,"data":{"text":"[x\u001b](https://e.example/\u001b\u0007) `+attack+`"}`)
	a.stream(t, 4, "notice", `,"data":{"message":"`+attack+`"}`)
	a.receive(t, `{"method":"login","params":{"message":"`+attack+`"}}`)
	a.draw()
	cells, _, _ := a.canvas.Screen.(tcell.SimulationScreen).GetContents()
	for _, cell := range cells {
		for _, r := range cell.Runes {
			if r < 0x20 || r >= 0x7f && r < 0xa0 || r == 0x202e {
				t.Fatalf("control %U on screen", r)
			}
		}
	}
	for _, link := range a.state.LinkHits {
		if strings.ContainsFunc(link.Target, func(r rune) bool { return r < 0x20 }) {
			t.Fatalf("control in link %q", link.Target)
		}
	}
	if !strings.Contains(a.text(), "safe") {
		t.Fatal(a.text())
	}
}

// E5: a large paste and a large transcript stay responsive.
func TestAppStaysResponsive(t *testing.T) {
	a, _ := testApp(t)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(120, 40)
	a.stream(t, 1, "turn_started", "")
	chunk := strings.Repeat("A long line of words with 界 and `code` in it. ", 4) + `\n\n`
	for i := range 500 {
		a.stream(t, i+2, "text_delta", `,"data":{"text":"## Part\n`+chunk+`"}`)
	}
	a.draw()
	timed := func(label string, limit time.Duration, run func()) {
		t.Helper()
		start := time.Now()
		run()
		if elapsed := time.Since(start); elapsed > limit && !raceEnabled {
			t.Errorf("%s took %v", label, elapsed)
		}
	}
	// The limits are far above the observed times, to fail only on a
	// change of growth.
	timed("warm frames", 2*time.Second, func() {
		for range 50 {
			a.press(tcell.KeyPgUp, tcell.ModNone)
			a.draw()
		}
	})
	timed("large paste", 2*time.Second, func() {
		a.event(tcell.NewEventPaste(true))
		for range 100_000 {
			a.event(tcell.NewEventKey(tcell.KeyRune, 'x', tcell.ModNone))
		}
		a.event(tcell.NewEventPaste(false))
		a.draw()
	})
	timed("typing after paste", time.Second, func() {
		for range 50 {
			a.typeText("y")
			a.draw()
		}
	})
	if got := a.editor.ExpandedText(); len(got) != 100_050 {
		t.Fatal(len(got))
	}
}

func TestHintNamesSendModeQueueAndQuestionKeys(t *testing.T) {
	a, _ := readyApp(t)
	a.state.Busy, a.queueMode = true, true
	a.state.Queued = append(a.state.Queued, NewQueuedPrompt("next", nil))
	want := "Esc cancel · send: queue · Alt+Enter steer · Alt+Up edit queue · Ctrl+O details"
	if got := a.hint(); got != want {
		t.Fatalf("hint = %q", got)
	}
	form := &QuestionForm{}
	form.Question.Multiple, form.Question.AllowCustom = true, true
	want = "↑↓ select · Space toggle · Enter answer · Tab/Enter custom · Esc cancel"
	if got := questionHint(form); got != want {
		t.Fatalf("question hint = %q", got)
	}
}
