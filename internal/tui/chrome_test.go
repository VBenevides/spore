package tui

import (
	"strings"
	"testing"
	"time"

	"github.com/gdamore/tcell/v2"
)

func typed(text string) *Editor {
	editor := &Editor{}
	for _, c := range text {
		editor.Insert(c)
	}
	return editor
}

func TestPlanLayoutMatchesRustWhenRowsFit(t *testing.T) {
	// Heights come from the ratatui solver for the same constraints.
	state := greetingState("session")
	state.Preferences.FooterDetails = false
	plan := PlanLayout(state, typed(""), ChromeInput{Chat: true}, Rect{0, 0, 80, 30})
	got := []int{plan.Header.Height, plan.Transcript.Height, plan.Status.Height, plan.Composer.Height, plan.Footer.Height, plan.Hint.Height}
	for i, want := range []int{1, 20, 3, 3, 2, 1} {
		if got[i] != want {
			t.Fatal(got)
		}
	}
	state.Queued = []QueuedPrompt{{Text: "a"}, {Text: "b"}}
	plan = PlanLayout(state, typed("1\n2\n3\n4\n5\n6\n7\n8\n9\n10"), ChromeInput{Chat: true, Attachments: true, PopupHeight: 10}, Rect{0, 0, 80, 40})
	if plan.Composer.Height != 10 || plan.Queue.Height != 3 || plan.Preview.Height != 12 {
		t.Fatal(plan)
	}
}

func TestPlanLayoutNeverOverflows(t *testing.T) {
	state := greetingState("session")
	state.Queued = []QueuedPrompt{{Text: "a"}}
	for height := range 45 {
		for width := range 8 {
			area := Rect{2, 3, width, height}
			plan := PlanLayout(state, typed("a\nb\nc"), ChromeInput{Chat: true, Attachments: true, PopupHeight: 12}, area)
			y := area.Y
			for _, rect := range []Rect{plan.Header, plan.Transcript, plan.Preview, plan.Queue, plan.Status, plan.Composer, plan.Footer, plan.Hint} {
				if rect.Height < 0 || rect.Y < y {
					t.Fatal(width, height, plan)
				}
				y = rect.Y + rect.Height
			}
			if y != area.Y+height {
				t.Fatal(width, height, plan)
			}
			if height > 0 && plan.Hint.Height != 1 {
				t.Fatal("hint lost", height)
			}
		}
	}
}

func screenText(canvas Canvas) []string {
	return screenTextRows(canvas.Screen.(tcell.SimulationScreen), canvas.Bounds())
}

func TestComposerDrawsBoxTextAndCaret(t *testing.T) {
	canvas := viewportScreen(t, 20, 4)
	state := greetingState("session")
	state.Preferences.ComposerLineNumbers = true
	state.DrawComposer(canvas, typed("one\ntwo"), nil, canvas.Bounds(), NewTheme(ColorTrueColor, false))
	canvas.Screen.Show()
	rows := screenText(canvas)
	if !strings.HasPrefix(rows[0], "╭───") || !strings.HasPrefix(rows[1], "│1 one") || !strings.HasPrefix(rows[2], "│2 two") {
		t.Fatal(rows)
	}
	x, y, visible := canvas.Screen.(tcell.SimulationScreen).GetCursor()
	if !visible || x != 6 || y != 2 {
		t.Fatal(x, y, visible)
	}
}

func TestComposerScrollTrackSelectionAndVimLabel(t *testing.T) {
	canvas := viewportScreen(t, 30, 4)
	state := greetingState("session")
	theme := NewTheme(ColorTrueColor, true)
	editor := typed("1\n2\n3\n4\n5")
	state.DrawComposer(canvas, editor, nil, canvas.Bounds(), theme)
	canvas.Screen.Show()
	rows := screenText(canvas)
	if state.ComposerScroll != 3 || state.ComposerMaxScroll != 3 || !strings.HasSuffix(rows[2], "#|") {
		t.Fatal(state.ComposerScroll, rows)
	}
	editor.SelectAll()
	manual := 0
	state.ComposerManualScroll = &manual
	state.DrawComposer(canvas, editor, &Vim{}, canvas.Bounds(), theme)
	canvas.Screen.Show()
	if rows := screenText(canvas); !strings.Contains(rows[0], " NORMAL ") || !strings.HasPrefix(rows[1], "|1") {
		t.Fatal(rows)
	}
	_, style, _ := canvas.Screen.Get(1, 1)
	if style != theme.Selection() {
		t.Fatal("selection")
	}
}

func TestStatusStripQueueAndScrollHint(t *testing.T) {
	canvas := viewportScreen(t, 60, 8)
	theme := NewTheme(ColorTrueColor, false)
	state := greetingState("session")
	state.Queued = []QueuedPrompt{{Text: "one"}, {Text: "two\n  words"}, {Text: "three"}, {Text: strings.Repeat("x", 80)}}
	state.Notes = []string{"old", "new \x1b[31mnote"}
	state.DrawQueue(canvas, Rect{0, 0, 60, 4}, theme)
	state.DrawStatusStrip(canvas, Rect{0, 4, 60, 3}, theme, time.Now())
	canvas.Screen.Show()
	rows := screenText(canvas)
	if !strings.HasPrefix(rows[0], "Queue (4)") || !strings.HasPrefix(rows[1], "[2/4] two words") || !strings.HasSuffix(rows[3], "…") {
		t.Fatal(rows)
	}
	if strings.TrimSpace(rows[5]) != "" || !strings.HasPrefix(rows[6], "[notice] new [31mnote") {
		t.Fatal(rows)
	}
	area := Rect{0, 0, 60, 8}
	state.DrawScrollHint(canvas, area, theme, nil)
	if state.ScrollHint != nil {
		t.Fatal("hint at the bottom")
	}
	state.TranscriptScroll = 3
	state.DrawScrollHint(canvas, area, theme, nil)
	canvas.Screen.Show()
	if state.ScrollHint == nil || !strings.Contains(screenText(canvas)[7], "Jump to latest message · Ctrl+End") {
		t.Fatal(screenText(canvas))
	}
	if !state.ScrollHintAt(state.ScrollHint.X, 7) {
		t.Fatal("click")
	}
	state.DrawScrollHint(canvas, area, theme, []Rect{area})
	if state.ScrollHint != nil {
		t.Fatal("hint over a panel")
	}
}

func TestWindowTitle(t *testing.T) {
	for workspace, want := range map[string]string{
		"/work/project":       "spore — project",
		"/work/a\x1bb/c\x07d": "spore — cd",
		"/":                   "spore",
		"":                    "spore",
	} {
		if got := windowTitle(workspace); got != want {
			t.Errorf("%q: %q, want %q", workspace, got, want)
		}
	}
}
