package tui

import (
	"encoding/json/jsontext"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// goalPage gives a client that read a finished page of an active goal.
func goalPage(t *testing.T, follow bool) (*app, *recordingSender) {
	t.Helper()
	a, sender := testApp(t)
	a.state.Goal = jsontext.Value(`{"status":"active","objective":"work"}`)
	loadOldPage(t, a, follow)
	return a, sender
}

func loadOldPage(t *testing.T, a *app, follow bool) {
	t.Helper()
	if a.state.Pages == nil {
		a.state.Pages = NewPager()
	}
	if err := a.state.Pages.LoadFrom(jsontext.Value(`{"index":0,"total":1,"text":"old page","offset":0}`), follow, nil); err != nil {
		t.Fatal(err)
	}
}

func userTexts(s *ClientState) (texts []string) {
	for _, entry := range s.View.Entries {
		if entry.Role == "user" {
			texts = append(texts, entry.Text)
		}
	}
	return texts
}

func startTurn(t *testing.T, a *app, turn string) {
	t.Helper()
	stateEvent(t, a.state, turn, protocol.TurnStartedEvent{}, time.Now())
}

var continued = []string{"Continue your goal"}

func TestGoalResumeOpensAFreshPage(t *testing.T) {
	a, sender := testApp(t)
	for _, turn := range []string{"turn-1", "turn-2"} {
		a.state.ActiveTurn, a.state.Busy = nil, false
		loadOldPage(t, a, false)
		a.enter("/goal resume")
		a.respond(t, sender, `"result":{"status":"active","objective":"work"}`)
		if !a.state.GoalResumePage || a.state.Pages.Text == nil {
			t.Fatal("before the turn", a.state.GoalResumePage)
		}
		startTurn(t, a, turn)
		if a.state.GoalResumePage || !a.state.Pages.FollowLatest || a.state.Pages.Text != nil || !slices.Equal(userTexts(a.state), continued) || strings.Contains(a.state.Display(), "old page") {
			t.Fatal(turn, a.state.GoalResumePage, userTexts(a.state), a.state.Display())
		}
	}
}

func TestGoalStatusAndFailedResumeOpenNoPage(t *testing.T) {
	for _, test := range [][2]string{
		{"/goal status", `"result":{"status":"active","objective":"work"}`},
		{"/goal resume", `"error":{"code":-32000,"message":"no goal"}`},
		{"/goal resume", `"result":{"status":"completed","objective":"work"}`},
	} {
		a, sender := testApp(t)
		a.enter(test[0])
		a.respond(t, sender, test[1])
		if a.state.GoalResumePage || a.state.HelpScroll != nil {
			t.Fatal(test, a.state.GoalResumePage)
		}
	}
}

func TestGoalStatusShowsItsResult(t *testing.T) {
	long := "Use /skill:todo-solver to complete every pending item in the active TODO file until every item is complete or blocked. Do not wait for user decisions."
	for _, test := range [][2]string{
		{`"result":null`, "No goal is recorded."},
		{`"error":{"code":-32000,"message":"compaction is in progress; cancel or wait"}`, "Compaction is in progress; cancel or wait."},
		{`"result":{"status":"paused","turns":0,"tokens":0,"budget":{"max_tokens":50000000},"objective":"` + long + `"}`, "Goal paused"},
	} {
		a, sender := testApp(t)
		a.enter("/goal status")
		a.respond(t, sender, test[0])
		if !strings.Contains(lastNote(a), test[1]) {
			t.Fatal(test[1], lastNote(a))
		}
		if screen := a.text(); !strings.Contains(screen, test[1]) {
			t.Fatal(test[1], screen)
		}
	}
}

func TestGoalChangeShowsBothGoalsAndStartsTheObjective(t *testing.T) {
	for _, command := range []string{"/goal set new objective", "/goal select solve", "/goal select quality", "/goal select full-analysis", "/goal select document", "/goal select custom"} {
		for _, status := range []string{"active", "paused", "stopped", "completed"} {
			a, sender := readyApp(t)
			a.state.Goal = jsontext.Value(`{"objective":"stale cached objective","status":"paused"}`)
			a.enter(command)
			a.respond(t, sender, `"result":{"id":"new-id","status":"active","objective":"new objective","turns":0,"tokens":0,"budget":{"max_tokens":50000000},"previous_goal":{"id":"old-id","status":"`+status+`","objective":"old objective"}}`)
			goal, _ := snapshotObject(a.state.Goal)
			if stringValue(goal["id"]) != "new-id" || stringValue(goal["objective"]) != "new objective" {
				t.Fatal(command, status, string(a.state.Goal))
			}
			var output string
			for _, section := range a.state.Sections() {
				if section.Kind == "command" {
					output = section.Text
					break
				}
			}
			if !strings.HasPrefix(output, "$ "+command+"\nPrevious goal ("+status+") · old objective\nNew goal:\nGoal active") || !strings.HasSuffix(output, "new objective") || strings.Contains(output, "stale") {
				t.Fatal(command, status, output)
			}
			if len(sender.commands) != 1 || !a.state.GoalResumePage || a.editor.ExpandedText() != "" {
				t.Fatal(command, status, sender.commands, a.editor.ExpandedText())
			}
		}
	}
}

func TestFailedGoalChangeKeepsTheGoal(t *testing.T) {
	a, sender := testApp(t)
	previous := `{"id":"old-id","objective":"keep me","status":"paused"}`
	a.state.Goal = jsontext.Value(previous)
	a.enter("/goal select missing")
	a.respond(t, sender, `"error":{"message":"no goal template with this name exists"}`)
	if string(a.state.Goal) != previous || a.state.GoalResumePage {
		t.Fatal(string(a.state.Goal))
	}
}

func TestAutomaticContinuationPages(t *testing.T) {
	a, _ := goalPage(t, true)
	for _, turn := range []string{"turn-1", "turn-2"} {
		a.state.ActiveTurn, a.state.Busy = nil, false
		loadOldPage(t, a, true)
		startTurn(t, a, turn)
		if a.state.Pages.Text != nil || !a.state.Pages.FollowLatest || !slices.Equal(userTexts(a.state), continued) || strings.Contains(a.state.Display(), "old page") {
			t.Fatal(turn, userTexts(a.state), a.state.Display())
		}
	}

	// A reader who scrolled back keeps the page.
	a, _ = goalPage(t, true)
	a.state.Pages.Scroll = 12
	startTurn(t, a, "turn-1")
	if a.state.Pages.Text == nil || *a.state.Pages.Text != "old page" || a.state.Pages.Scroll != 12 || !a.state.pageSelected() || len(userTexts(a.state)) != 0 {
		t.Fatal("scrolled reader", a.state.Pages.Scroll, userTexts(a.state))
	}

	a, _ = goalPage(t, true)
	a.state.Goal = nil
	startTurn(t, a, "turn-1")
	if len(userTexts(a.state)) != 0 {
		t.Fatal("no goal", userTexts(a.state))
	}

	a, _ = goalPage(t, true)
	side := "side"
	a.state.SideTurn = &side
	startTurn(t, a, side)
	if len(userTexts(a.state)) != 0 || a.state.Pages.Text == nil {
		t.Fatal("side turn", userTexts(a.state))
	}

	a, _ = goalPage(t, true)
	a.state.Submitted("my own question", nil)
	startTurn(t, a, "turn-1")
	if !slices.Equal(userTexts(a.state), []string{"my own question"}) {
		t.Fatal("user prompt", userTexts(a.state))
	}

	a, _ = testApp(t)
	a.state.Goal = jsontext.Value(`{"status":"active","objective":"work"}`)
	a.state.View.Entries = append(a.state.View.Entries, Entry{Role: "assistant", Text: "earlier answer"})
	a.state.TranscriptScroll = 9
	startTurn(t, a, "turn-1")
	if a.state.TranscriptScroll != 9 || a.state.View.Entries[0].Text != "earlier answer" || len(userTexts(a.state)) != 0 {
		t.Fatal("held transcript", a.state.TranscriptScroll, userTexts(a.state))
	}

	// A failed continuation keeps its page and shows the failure.
	a, _ = goalPage(t, true)
	startTurn(t, a, "turn-1")
	stateEvent(t, a.state, "turn-1", protocol.TurnFinishedEvent{Text: "provider quota is exhausted", Status: "failed"}, time.Now())
	if a.state.Status != "failed" || !slices.Equal(userTexts(a.state), continued) || !strings.Contains(a.state.Display(), "provider quota is exhausted") || a.state.Goal == nil {
		t.Fatal(a.state.Status, a.state.Display())
	}
}

func TestSilentGoalRead(t *testing.T) {
	a, sender := testApp(t)
	a.goalSession, a.settingsAsked = "", true
	for _, busy := range []bool{true, false} {
		a.state.Busy = busy
		a.syncGoal()
	}
	a.syncGoal()
	if len(sender.commands) != 1 || sender.commands[0] != (protocol.GoalStatusCommand{}) {
		t.Fatal("one read for each session", sender.commands)
	}
	a.respond(t, sender, `"result":{"status":"active","objective":"work"}`)
	goal, _ := snapshotObject(a.state.Goal)
	if stringValue(goal["status"]) != "active" || len(a.state.View.Entries) != 0 {
		t.Fatal(string(a.state.Goal), a.state.View.Entries)
	}
	// The restarted client opens a page for an automatic continuation.
	loadOldPage(t, a, true)
	startTurn(t, a, "turn-1")
	if !slices.Equal(userTexts(a.state), continued) || a.state.Pages.Text != nil {
		t.Fatal(userTexts(a.state))
	}

	a.state.ActiveTurn, a.state.Busy = nil, false
	a.state.Snapshot["session"] = jsontext.Value(`"s2"`)
	sender.commands = sender.commands[:1]
	a.syncGoal()
	if len(sender.commands) != 2 {
		t.Fatalf("a new session reads again %T %T %T", sender.commands[0], sender.commands[1], sender.commands[2])
	}

	for _, reply := range []string{`"result":null`, `"result":{"status":"completed"}`, `"error":{"code":-32000,"message":"no goal"}`} {
		a, sender := testApp(t)
		a.goalSession = ""
		a.syncGoal()
		a.respond(t, sender, reply)
		goal, _ := snapshotObject(a.state.Goal)
		if stringValue(goal["status"]) == "active" || len(a.state.View.Entries) != 0 {
			t.Fatal(reply, string(a.state.Goal), a.state.View.Entries)
		}
	}
}

func TestReloadedPageKeepsTheServerIndex(t *testing.T) {
	pager := NewPager()
	if err := pager.LoadFrom(jsontext.Value(`{"index":1,"total":2,"text":"continued answer","offset":0}`), false, nil); err != nil {
		t.Fatal(err)
	}
	if pager.Total != 2 || pager.Index == nil || *pager.Index != 1 || !strings.Contains(*pager.Text, "continued") {
		t.Fatal(pager.Total, pager.Index)
	}
}
