package tui

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestCompletedTurnTimerDoesNotDependOnPageSnapshot(t *testing.T) {
	id, elapsed, zero := uint64(3), uint64(15581), uint64(0)
	for _, test := range []struct {
		name, page, status string
		prompt, elapsed    *uint64
		want               bool
	}{
		{"missing page", "", "completed", &id, &elapsed, true},
		{"null page", "null", "completed", &id, &elapsed, true},
		{"stale page", `{"prompt_id":2}`, "completed", &id, &elapsed, true},
		{"zero page", `{"prompt_id":0}`, "completed", &id, &elapsed, true},
		{"matching page", `{"prompt_id":3}`, "completed", &id, &elapsed, true},
		{"missing prompt", "", "completed", nil, &elapsed, true},
		{"zero elapsed", "", "completed", &id, &zero, true},
		{"missing elapsed", "", "completed", &id, nil, false},
		{"failed", "", "failed", &id, &elapsed, true},
		{"cancelled", "", "cancelled", &id, &elapsed, true},
	} {
		t.Run(test.name, func(t *testing.T) {
			var s ClientState
			now := time.Now()
			s.Submitted("capture the desktop", nil)
			if test.page != "" {
				s.Snapshot = map[string]jsontext.Value{"page": jsontext.Value(test.page)}
			}
			stateEvent(t, &s, "turn", protocol.TurnStartedEvent{}, now)
			stateEvent(t, &s, "turn", protocol.TextDeltaEvent{Text: "Captured."}, now)
			finish := protocol.TurnFinishedEvent{Text: "Captured.", Status: test.status, PromptID: test.prompt, ElapsedMS: test.elapsed}
			stateEvent(t, &s, "turn", finish, now)
			stateEvent(t, &s, "turn", finish, now)
			timers := 0
			for _, entry := range s.View.Entries {
				if entry.Role == "timer" {
					timers++
				}
			}
			want := 0
			if test.want {
				want = 1
			}
			if s.Busy || timers != want {
				t.Fatalf("busy=%v timers=%d, want %d", s.Busy, timers, want)
			}
			if test.want && s.View.Entries[len(s.View.Entries)-1].Role != "timer" {
				t.Fatal("completion marker moved before final answer")
			}
		})
	}
}

func TestUnrelatedAndDetachedCompletionDoNotAddPrimaryTimer(t *testing.T) {
	var s ClientState
	now := time.Now()
	s.Submitted("primary", nil)
	stateEvent(t, &s, "main", protocol.TurnStartedEvent{}, now)
	id, elapsed := uint64(3), uint64(1000)
	finish := protocol.TurnFinishedEvent{Text: "other", Status: "completed", PromptID: &id, ElapsedMS: &elapsed}
	stateEvent(t, &s, "unrelated", finish, now)
	if err := s.BeginSideTurn("s1", "side"); err != nil {
		t.Fatal(err)
	}
	stateEvent(t, &s, "side", finish, now)
	if !s.Busy || !sameTurn(s.ActiveTurn, "main") {
		t.Fatal("another completion ended the primary turn")
	}
	for _, entry := range s.View.Entries {
		if entry.Role == "timer" {
			t.Fatal("another completion added a primary timer")
		}
	}
}

func TestPublicActionSummariesStayBeforeTheirTools(t *testing.T) {
	var s ClientState
	s.View.Submitted("inspect the desktop", nil)
	s.View.Apply("turn", protocol.TurnStartedEvent{})
	for _, step := range []struct{ id, summary string }{
		{"shot", "I will capture the desktop.\n"},
		{"windows", "The capture is ready. I will list the windows.\n"},
	} {
		s.View.Apply("turn", protocol.TextDeltaEvent{Text: step.summary})
		s.View.Apply("turn", protocol.ToolStartedEvent{ID: step.id, Name: "computer_use", Arguments: jsontext.Value(`{"action":"screenshot"}`)})
		s.View.Apply("turn", protocol.ToolFinishedEvent{ID: step.id, Output: `{"monitor":"DP-1"}`})
	}
	s.View.Apply("turn", protocol.TextDeltaEvent{Text: "Finished."})
	s.View.Finish("turn", "Finished.", "completed")
	sections := s.Sections()
	if len(sections) != 6 {
		t.Fatalf("sections=%d, want user, summary, tool, summary, tool, result", len(sections))
	}
	for i, want := range []struct{ kind, text string }{
		{KindUser, "inspect the desktop"},
		{KindAssistant, "I will capture the desktop.\n"},
		{KindTool, "computer_use"},
		{KindAssistant, "The capture is ready. I will list the windows.\n"},
		{KindTool, "computer_use"},
		{KindAssistant, "Finished."},
	} {
		if sections[i].Kind != want.kind || !strings.HasPrefix(sections[i].Text, want.text) {
			t.Fatalf("section %d = %+v, want %s %q", i, sections[i], want.kind, want.text)
		}
	}
}

func TestFinalResultWithoutDeltasPreservesEarlierSummary(t *testing.T) {
	for _, status := range []string{"completed", "failed", "cancelled"} {
		t.Run(status, func(t *testing.T) {
			var v TranscriptView
			v.Apply("turn", protocol.TurnStartedEvent{})
			v.Apply("turn", protocol.TextDeltaEvent{Text: "I will capture."})
			v.Apply("turn", protocol.ToolStartedEvent{ID: "shot", Name: "computer_use"})
			v.Apply("turn", protocol.ToolFinishedEvent{ID: "shot", Output: "captured"})
			v.Finish("turn", "Final result.", status)
			if len(v.Entries) != 3 || v.EntryText(v.Entries[0]) != "I will capture." || v.EntryText(v.Entries[2]) != "Final result." {
				t.Fatal("summary or final result lost", v.Entries)
			}
			wantRole := "assistant"
			if status == "failed" {
				wantRole = "error"
			}
			if v.Entries[0].Role != "assistant" || v.Entries[2].Role != wantRole {
				t.Fatal("failure changed the earlier summary", v.Entries)
			}
		})
	}
}

func TestDiscardAfterToolDoesNotReplayEarlierSummary(t *testing.T) {
	var v TranscriptView
	v.Apply("turn", protocol.TurnStartedEvent{})
	v.Apply("turn", protocol.TextDeltaEvent{Text: "Plan 🐈"})
	v.Apply("turn", protocol.ToolStartedEvent{ID: "shot", Name: "computer_use"})
	v.Apply("turn", protocol.TextDeltaEvent{Text: "retry🐈"})
	v.Apply("turn", protocol.ResponseDiscardedEvent{TextBytes: 1})
	v.Apply("turn", protocol.TextDeltaEvent{Text: " fixed"})
	if v.EntryText(v.Entries[0]) != "Plan 🐈" || v.EntryText(v.Entries[2]) != "retry fixed" {
		t.Fatal("discard damaged segment boundaries", v.Entries)
	}
	v.Apply("turn", protocol.ResponseDiscardedEvent{TextBytes: 10000})
	v.Apply("turn", protocol.TextDeltaEvent{Text: "replacement"})
	if v.EntryText(v.Entries[0]) != "Plan 🐈" || v.EntryText(v.Entries[2]) != "replacement" {
		t.Fatal("oversized discard hid replacement text", v.Entries)
	}
}

func TestNativeScreenshotHasVisibleFallbackCells(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot.png"), 1365, 768)
	var jobs []func() func()
	store := &imageStore{native: true, later: func(work func() func()) { jobs = append(jobs, work) }}
	section := Section{Kind: KindTool, Text: "TOOL computer_use\noutput: captured", Images: []string{"shot.png"}}
	options := RenderOptions{Width: 100, Theme: Theme{Mode: ColorTrueColor}, Images: store, place: imagePlace{workspace: workspace}}
	RenderSection(section, options)
	if len(jobs) != 1 {
		t.Fatalf("decode jobs=%d", len(jobs))
	}
	jobs[0]()()
	out := RenderSection(section, options)
	if len(out.Images) != 1 || len(out.Images[0].Image.RGBA) == 0 {
		t.Fatal("missing native screenshot")
	}
	fallbackRows := 0
	for _, line := range out.Lines {
		if strings.Contains(line.Text(), "▀") {
			fallbackRows++
		}
	}
	if fallbackRows != out.Images[0].Image.Area.Height {
		t.Fatalf("fallback rows=%d image rows=%d", fallbackRows, out.Images[0].Image.Area.Height)
	}
	// A graphics write failure must not reuse a native-only cache entry.
	store.native = false
	fallback := store.thumbnail(options.place, "shot.png", 96, 10, out.Background)
	if len(jobs) != 2 {
		t.Fatal("graphics mode change reused the old thumbnail")
	}
	jobs[1]()()
	if len(fallback.rgba) != 0 || fallback.lines[0][0].Text != "▀" {
		t.Fatal("non-native fallback is blank")
	}
}

func TestScreenshotDecodeFailureShowsAnExplicitCaption(t *testing.T) {
	workspace := t.TempDir()
	path := filepath.Join(workspace, "shot.png")
	writePixels(t, path, 40, 20)
	var work func() func()
	store := &imageStore{native: true, later: func(job func() func()) { work = job }}
	section := Section{Kind: KindTool, Text: "TOOL computer_use", Images: []string{"shot.png"}}
	options := RenderOptions{Width: 80, Theme: Theme{Mode: ColorTrueColor}, Images: store, place: imagePlace{workspace: workspace}}
	RenderSection(section, options)
	// The file can disappear between reading its header and decoding its body.
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	work()()
	out := RenderSection(section, options)
	var text strings.Builder
	for _, line := range out.Lines {
		text.WriteString(line.Text())
	}
	if len(out.Images) != 0 || !strings.Contains(text.String(), "[Screenshot preview unavailable] shot.png") {
		t.Fatalf("missing preview diagnostic: %s", text.String())
	}
}

func TestClippedNativeScreenshotKeepsFallbackPixels(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot.png"), 1365, 768)
	var jobs []func() func()
	var s ClientState
	s.Preferences = DefaultPreferences()
	s.setSnapshotField("workspace", workspace)
	s.Images = &imageStore{native: true, later: func(work func() func()) { jobs = append(jobs, work) }}
	s.View.Entries = []Entry{{Role: "tool", Text: "computer_use\noutput: captured", Images: []string{"shot.png"}}}
	canvas := viewportScreen(t, 100, 6)
	frame := TranscriptFrame{Area: Rect{0, 0, 100, 6}, Native: true}
	theme := Theme{Mode: ColorTrueColor}
	s.DrawTranscript(canvas, frame, theme)
	if len(jobs) != 1 {
		t.Fatalf("decode jobs=%d", len(jobs))
	}
	jobs[0]()()
	s.DrawTranscript(canvas, frame, theme)
	if len(s.NativeImages) != 0 {
		t.Fatal("clipped native image should use the cell fallback")
	}
	found := false
	for y := range 6 {
		for x := range 100 {
			text, _, _ := canvas.Screen.Get(x, y)
			found = found || text == "▀"
		}
	}
	if !found {
		t.Fatal("clipped screenshot has no visible fallback pixels")
	}
}
