package tui

import (
	"encoding/json/jsontext"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func lastNote(a *app) string {
	// A short result is a notice; a long report is a command block.
	if note := a.state.CommandNoteText; note != nil {
		return *note
	}
	for i := len(a.state.View.Entries) - 1; i >= 0; i-- {
		if a.state.View.Entries[i].Role == "command" {
			_, text, _ := strings.Cut(a.state.View.Entries[i].Text, "\n")
			if text == "" {
				return a.state.View.Entries[i].Text
			}
			return text
		}
	}
	return ""
}

func notices(a *app) string { return strings.Join(a.state.Notes, "\n") }

func TestSavedSettingDuringATurnKeepsTheShownValue(t *testing.T) {
	for input, result := range map[string]string{
		"/mode plan":              `{"mode":"plan","deferred":true}`,
		"/delegate off":           `{"enabled":false,"deferred":true}`,
		"/approval-policy strict": `{"approval_policy":"strict","deferred":true}`,
		"/adhd on":                `{"adhd":true,"deferred":true}`,
	} {
		a, sender := testApp(t)
		for key, value := range map[string]string{"mode": `"exec"`, "delegation": `{"enabled":true}`, "approval_policy": `"lax"`, "adhd": `false`} {
			a.state.Snapshot[key] = jsontext.Value(value)
		}
		a.enter(input)
		a.respond(t, sender, `"result":`+result)
		if !strings.Contains(lastNote(a), "Saved. The change applies when the current turn ends.") {
			t.Fatal(input, lastNote(a))
		}
		s := a.state.Snapshot
		if string(s["mode"]) != `"exec"` || string(s["delegation"]) != `{"enabled":true}` || string(s["approval_policy"]) != `"lax"` || string(s["adhd"]) != `false` {
			t.Fatal(input, s)
		}
	}
}

func TestSettingReplies(t *testing.T) {
	a, sender := readyApp(t)
	for _, test := range []struct{ input, result, key, value, note string }{
		{"/delegate", `{"enabled":true}`, "delegation", `"enabled":true`, "Sub-agents: ON"},
		{"/delegate off", `{"enabled":false}`, "delegation", `"enabled":false`, "Sub-agents: OFF"},
		{"/mode act", `{"mode":"exec"}`, "mode", `"exec"`, ""},
		{"/approval-policy strict", `{"approval_policy":"strict"}`, "approval_policy", `"strict"`, ""},
	} {
		a.enter(test.input)
		if a.menuOpen() {
			t.Fatal("a quick command opened a window", test.input)
		}
		a.respond(t, sender, `"result":`+test.result)
		if !strings.Contains(string(a.state.Snapshot[test.key]), test.value) || !strings.Contains(lastNote(a), test.note) {
			t.Fatal(test.input, string(a.state.Snapshot[test.key]), lastNote(a))
		}
	}
	sent := len(sender.commands)
	a.enter("/delegate status")
	if len(sender.commands) != sent || !strings.Contains(lastNote(a), "Sub-agents: OFF") {
		t.Fatal(lastNote(a))
	}
}

func TestPromptKeepsLeadingSpace(t *testing.T) {
	for _, text := range []string{"  indented", "\tindented", " \tindented"} {
		a, sender := testApp(t)
		a.enter(text)
		if got := lastPrompt(t, sender); got.Text != text {
			t.Fatalf("%q %q", text, got.Text)
		}
	}
}

func TestInlineCommandsKeepOrDiscardTheDraft(t *testing.T) {
	for input, draft := range map[string]string{"Test //settings": "Test", "Test //settings again": "Test again", "Test //settings ": "Test"} {
		a, sender := testApp(t)
		a.settingsAsked = true
		a.enter(input)
		if len(sender.commands) != 1 || sender.commands[0] != (protocol.GetSettingsCommand{}) || a.editor.Text() != draft {
			t.Fatal(input, sender.commands, a.editor.Text())
		}
	}
	a, sender := testApp(t)
	a.enter("Test //clear again")
	if len(sender.commands) != 0 || a.editor.Text() != "" {
		t.Fatal(sender.commands, a.editor.Text())
	}
}

func TestCompactionReplies(t *testing.T) {
	a, sender := testApp(t)
	a.enter("/compact")
	if a.menuOpen() || !a.state.ManualCompaction {
		t.Fatal("compaction must leave the chat usable")
	}
	a.enter("/compact")
	if len(sender.commands) != 1 {
		t.Fatal("a second compaction was sent")
	}
	a.respond(t, sender, `"result":{"compacted":true,"through":2}`)
	if a.state.ManualCompaction || !strings.Contains(lastNote(a), "Context compacted through page 2.") {
		t.Fatal(lastNote(a))
	}
	sent := len(sender.commands)
	a.enter("/compact")
	if sender.last() != (protocol.CompactCommand{}) || len(sender.commands) <= sent {
		t.Fatal("no new compaction")
	}

	// A new session and a lost connection end the local compaction state.
	stateEvent(t, a.state, "", protocol.ContextCompactionEvent{Active: true}, time.Now())
	if err := a.state.AcceptResult(jsontext.Value(`{"session":"other","compacting":false}`), time.Now()); err != nil {
		t.Fatal(err)
	}
	if a.state.ManualCompaction || a.state.IsCompacting() || a.state.CanCancel() || a.state.Status != "Ready" {
		t.Fatal(a.state.ManualCompaction, a.state.Status)
	}
	a.enter("/compact")
	stateEvent(t, a.state, "", protocol.ContextCompactionEvent{Active: true}, time.Now())
	a.state.Disconnected(time.Now())
	if a.state.ManualCompaction || a.state.IsCompacting() || a.state.CanCancel() || a.state.Status != "Disconnected" {
		t.Fatal(a.state.ManualCompaction, a.state.Status)
	}
}

// A turn and automatic compaction do not end a manual compaction.
func TestManualCompactionOutlivesATurn(t *testing.T) {
	a, _ := testApp(t)
	a.enter("/compact")
	stage := func(name string) *string { return &name }
	event := func(turn string, kind protocol.EventKind) { stateEvent(t, a.state, turn, kind, time.Now()) }
	event("", protocol.ContextCompactionEvent{Active: true, Stage: stage("preparing")})
	event("t1", protocol.TurnStartedEvent{})
	event("t1", protocol.ContextCompactionEvent{Active: true, Stage: stage("summarizing")})
	event("t1", protocol.ContextCompactionEvent{Stage: stage("complete")})
	event("t1", protocol.TurnFinishedEvent{Text: "answer", Status: "completed"})
	if !a.state.IsCompacting() || !a.state.CanCancel() || a.state.Status != "Compacting context" {
		t.Fatal(a.state.Status)
	}
	event("", protocol.ContextCompactionEvent{Stage: stage("complete")})
	if a.state.IsCompacting() || a.state.CanCancel() {
		t.Fatal("compaction stayed active")
	}
}

func TestDetachedPageInput(t *testing.T) {
	side := "side"
	a, sender := testApp(t)
	a.state.Pages = NewPager()
	a.state.Pages.ViewDetached = &side
	a.enter("follow up")
	if got, ok := sender.last().(protocol.BtwCommand); !ok || got.Text != "follow up" || got.Session == nil || *got.Session != side {
		t.Fatal(sender.commands)
	}

	a, sender = testApp(t)
	a.enter("/attach assets/note.png")
	a.state.Pages = NewPager()
	a.state.Pages.ViewDetached = &side
	a.enter("follow up")
	if len(sender.commands) != 0 || !strings.Contains(notices(a), "Detached pages do not carry attachments; clear them or open a prompt page first.") || !slices.Equal(a.attachments, []string{"assets/note.png"}) || a.editor.Text() != "follow up" {
		t.Fatal(sender.commands, a.attachments, notices(a))
	}

	a, sender = testApp(t)
	a.state.Pages = NewPager()
	a.state.Pages.ViewDetached = &side
	turn := "turn-side"
	a.state.DetachedTurn = &turn
	a.enter("follow up")
	if len(sender.commands) != 0 || !strings.Contains(notices(a), "Wait for the detached answer to finish.") {
		t.Fatal(sender.commands, notices(a))
	}

	// A queued follow-up of the main turn ignores the detached view.
	a, sender = testApp(t)
	a.state.Pages = NewPager()
	a.state.Pages.ViewDetached = &side
	a.state.Queued = []QueuedPrompt{{Text: "main follow up"}}
	a.background()
	if got := lastPrompt(t, sender); got.Text != "main follow up" {
		t.Fatal(got)
	}
}

// A refused side request does not end the running main turn.
func TestRefusedSideRequestKeepsTheMainTurnBusy(t *testing.T) {
	a, sender := testApp(t)
	main := "main"
	a.state.Busy, a.state.ActiveTurn = true, &main
	a.enter("/btw question")
	a.respond(t, sender, `"error":{"code":-32000,"message":"side request rejected"}`)
	if !a.state.Busy || a.state.ActiveTurn == nil || *a.state.ActiveTurn != main {
		t.Fatal("the main turn still runs", a.state.Busy)
	}
}

func TestSteeringAndQueueModes(t *testing.T) {
	a, sender := testApp(t)
	turn := "turn-1"
	a.state.Busy, a.state.ActiveTurn = true, &turn
	a.enter("/send-queue always")
	a.editor.Clear()
	a.typeText("steer now")
	a.press(tcell.KeyEnter, tcell.ModAlt)
	got, ok := sender.last().(protocol.SteerCommand)
	if !ok || got.Text != "steer now" || got.TurnID != turn || got.Session != "s1" || !a.queueMode || len(a.state.Queued) != 0 {
		t.Fatal(sender.commands, a.queueMode, a.state.Queued)
	}
	a.enter("later")
	if len(a.state.Queued) != 1 || a.state.Queued[0].Text != "later" {
		t.Fatal(a.state.Queued)
	}
	for len(a.state.Queued) < 8 {
		a.state.Queued = append(a.state.Queued, QueuedPrompt{Text: "queued"})
	}
	a.enter("overflow")
	if len(a.state.Queued) != 8 || a.editor.Text() != "overflow" || !strings.Contains(notices(a), "Follow-up queue is full; input was retained.") {
		t.Fatal(len(a.state.Queued), notices(a))
	}
	sent := len(sender.commands)
	a.state.ActiveTurn = nil
	a.editor.Clear()
	a.typeText("too early")
	a.press(tcell.KeyEnter, tcell.ModAlt)
	if len(sender.commands) != sent || a.editor.Text() != "too early" || !strings.Contains(notices(a), "Wait for the active turn to start, then press Enter to steer.") {
		t.Fatal(sender.commands[sent:], notices(a))
	}

	a.state.ActiveTurn = &turn
	a.state.Queued = a.state.Queued[:1]
	a.editor.Clear()
	a.enter("/send-steer always")
	if a.queueMode || !strings.Contains(lastNote(a), "Send mode: steer (Enter steers the active turn).") || len(a.state.Queued) != 1 {
		t.Fatal(lastNote(a))
	}
	a.enter("change direction")
	if got, ok := sender.last().(protocol.SteerCommand); !ok || got.Text != "change direction" || len(a.state.Queued) != 1 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"queued":false,"applied":true}`)
	if !strings.Contains(lastNote(a), "Steering applied.") || len(a.state.Queued) != 1 {
		t.Fatal(lastNote(a))
	}
	a.enter("too late")
	a.respond(t, sender, `"error":{"message":"the turn ended"}`)
	if !strings.Contains(notices(a), "The turn ended.") {
		t.Fatal(notices(a))
	}

	// Alt+Enter on an idle client is a normal send.
	a, sender = testApp(t)
	a.typeText("now")
	a.press(tcell.KeyEnter, tcell.ModAlt)
	if lastPrompt(t, sender).Text != "now" || len(a.state.Queued) != 0 {
		t.Fatal(sender.commands)
	}
}

func TestPromptReplyTracksTheTurn(t *testing.T) {
	a, sender := testApp(t)
	a.enter("hello")
	a.respond(t, sender, `"result":{"accepted":true,"turn_id":"turn-1"}`)
	if a.state.ActiveTurn == nil || *a.state.ActiveTurn != "turn-1" {
		t.Fatal(a.state.ActiveTurn)
	}
	stateEvent(t, a.state, "turn-1", protocol.TurnStartedEvent{}, time.Now())
	a.enter("steer now")
	if got, ok := sender.last().(protocol.SteerCommand); !ok || got.TurnID != "turn-1" {
		t.Fatal(sender.commands)
	}
	stateEvent(t, a.state, "turn-1", protocol.TurnFinishedEvent{Status: "completed"}, time.Now())
	a.enter("after finish")
	if a.state.ActiveTurn != nil || lastPrompt(t, sender).Text != "after finish" {
		t.Fatal(sender.commands)
	}
}

func TestRejectedPromptReturnsToTheComposer(t *testing.T) {
	failure := `"error":{"code":-32000,"message":"session exceeds 64 MiB; start a new session"}`
	for _, attach := range []bool{false, true} {
		a, sender := testApp(t)
		if attach {
			a.enter("/attach image.png")
			a.editor.Clear()
		}
		a.enter("keep this draft")
		a.respond(t, sender, failure)
		if a.editor.Text() != "keep this draft" || a.state.Busy || a.state.Status != "Ready" || !strings.Contains(notices(a), "64 MiB") {
			t.Fatal(a.editor.Text(), a.state.Status, notices(a))
		}
		want := []string(nil)
		if attach {
			want = []string{"image.png"}
		}
		if !slices.Equal(a.attachments, want) {
			t.Fatal(a.attachments)
		}
	}
	a, sender := testApp(t)
	a.enter("accepted")
	a.respond(t, sender, `"result":{"accepted":true,"turn_id":"t1"}`)
	stateEvent(t, a.state, "t1", protocol.TurnStartedEvent{}, time.Now())
	stateEvent(t, a.state, "t1", protocol.TurnFinishedEvent{Status: "failed", Text: "boom"}, time.Now())
	if a.editor.Text() != "" || len(a.attachments) != 0 {
		t.Fatal("an accepted prompt returned", a.editor.Text())
	}
}
