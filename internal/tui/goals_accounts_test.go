package tui

import (
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const goalList = `"result":{"goals":[{"name":"ship","title":"Ship it","objective":"finish the work","builtin":true},{"name":"mine","objective":"my text","builtin":false}]}`

func TestGoalSetStartsTheFirstTurn(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/goal set fix all bugs")
	if sender.last() != (protocol.GoalSetCommand{Objective: "fix all bugs"}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"status":"active","objective":"fix all bugs","turns":0,"tokens":0,"budget":{"max_tokens":100}}`)
	a.background()
	if len(sender.commands) != 1 || a.editor.ExpandedText() != "" {
		t.Fatal("the server owns the first turn", sender.commands, a.editor.ExpandedText())
	}
	startTurn(t, a, "turn-1")
	if !a.state.Busy || !slices.Equal(userTexts(a.state), continued) || a.editor.ExpandedText() != "" {
		t.Fatal(a.state.Busy, userTexts(a.state), a.editor.ExpandedText())
	}
}

func TestGoalSelectionLeavesTheComposerToTheUser(t *testing.T) {
	for _, draft := range []string{"", "my next question"} {
		for _, menu := range []bool{false, true} {
			a, sender := readyApp(t)
			if menu {
				a.enter("/goal select")
				a.respond(t, sender, goalList)
				a.press(tcell.KeyEnter, 0)
			} else {
				a.enter("/goal select ship")
			}
			if sender.last() != (protocol.GoalSelectCommand{Name: "ship"}) {
				t.Fatal(menu, sender.commands)
			}
			sent := len(sender.commands)
			a.typeText(draft)
			a.respond(t, sender, `"result":{"status":"active","objective":"finish the work"}`)
			startTurn(t, a, "turn-1")
			a.background()
			if len(sender.commands) != sent || a.editor.ExpandedText() != draft || !a.state.Busy {
				t.Fatal(menu, draft, sender.commands, a.editor.ExpandedText())
			}
		}
	}
}

func TestPromptOrPauseBeforeTheGoalTurnDropsItsPage(t *testing.T) {
	active := `"result":{"status":"active","objective":"work"}`
	a, sender := readyApp(t)
	a.enter("/goal set work")
	a.respond(t, sender, active)
	a.enter("my own question")
	startTurn(t, a, "turn-1")
	if !slices.Equal(userTexts(a.state), []string{"my own question"}) {
		t.Fatal(userTexts(a.state))
	}

	a, sender = readyApp(t)
	a.enter("/goal set work")
	a.respond(t, sender, active)
	a.enter("/goal pause")
	a.respond(t, sender, `"result":{"status":"paused","objective":"work"}`)
	if a.state.GoalResumePage {
		t.Fatal("a paused goal waits for no turn")
	}
}

func TestGoalStatusShowsNoteWithoutATurn(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/goal")
	a.respond(t, sender, `"result":{"status":"paused","objective":"fix","turns":2,"tokens":5,"budget":{"max_tokens":100}}`)
	if !strings.Contains(a.text(), "Goal paused · 2 turns · 5/100 tokens · fix") || len(sender.commands) != 1 {
		t.Fatal(sender.commands, a.text())
	}
}

func TestGoalIsReadOncePerSession(t *testing.T) {
	a, sender := readyApp(t)
	a.goalSession = ""
	a.background()
	a.background()
	if len(sender.commands) != 1 || sender.last() != (protocol.GoalStatusCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"status":"paused"}`)
	if a.state.Goal == nil || len(a.state.Notes) != 0 {
		t.Fatal(a.state.Goal, a.state.Notes)
	}
}

func TestGoalMenuEditsAndDeletesCustomGoalsOnly(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/goal select")
	a.respond(t, sender, goalList)
	a.typeText("d")
	if a.confirm != nil || !strings.Contains(a.text(), "cannot be deleted") {
		t.Fatal(a.text())
	}
	a.typeText(" ")
	if !strings.Contains(a.text(), "Objective: finish the work") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyDown, 0)
	a.typeText("dn")
	if a.confirm != nil || len(sender.commands) != 1 {
		t.Fatal("cancel deleted")
	}
	a.typeText("dy")
	if sender.last() != (protocol.GoalDeleteCommand{Name: "mine"}) || a.picker != nil {
		t.Fatal(sender.commands)
	}
	a.enter("/goal select")
	a.respond(t, sender, goalList)
	a.press(tcell.KeyDown, 0)
	a.typeText("e")
	if a.editor.Text() != "/goal update mine my text" || a.picker != nil {
		t.Fatal(a.editor.Text())
	}
}

const accountList = `"result":{"accounts":[
 {"provider":"openai","account_id":"abcdefgh","label":null,"kind":"api_key","active":false,"status":"ok","remaining_percent":null,"cooldown_until":0},
 {"provider":"codex","account_id":"c1","label":"work","kind":"oauth","active":true,"status":"quota","remaining_percent":5,"cooldown_until":0}]}`

func TestAccountMenuSwitchesMovesAndLogsOut(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/accounts codex")
	a.respond(t, sender, accountList)
	screen := a.text()
	if !strings.Contains(screen, "✓ codex · work · OAuth · quota · 5% left · last used never") ||
		strings.Contains(screen, "openai") || !strings.Contains(screen, "+ Add account") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyDown, tcell.ModAlt)
	if sender.last() != (protocol.MoveAccountCommand{Provider: "codex", AccountID: "c1", Delta: 1}) {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.SelectAccountCommand{Provider: "codex", AccountID: "c1"}) || a.picker == nil {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"selected":{}}`)
	if !strings.Contains(a.text(), "Active account switched: codex · work") {
		t.Fatal(a.text())
	}
	a.typeText("x")
	if sender.last() != (protocol.LogoutAccountCommand{Provider: "codex", AccountID: "c1"}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"accounts":[]}`)
	if screen := a.text(); strings.Contains(screen, "OAuth · quota") || lastNote(a) != "Logged out: codex · work" {
		t.Fatal(screen)
	}
}

func TestStatsOpensReport(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/stats")
	a.respond(t, sender, `"result":{"rss_bytes":209715200,"retained_bytes":10485760,"in_memory_bytes":1048576,"records":3,"journal_bytes":2048,"pages":1,"message_bytes":1024,"server":{"pid":7},"parent":{"pid":8,"rss_kib":1024}}`)
	if a.help == nil {
		t.Fatal(a.text())
	}
	for _, want := range []string{"spore-server: pid 7 · 200.0 MB · 5% of RSS", "spore-tui: pid 8 · 1.0 MB", "messages: 1 KiB", "pages: 1"} {
		if !strings.Contains(a.help.text, want) {
			t.Fatal(want, a.help.text)
		}
	}
}

func TestCompletionReadsGoalNamesOnce(t *testing.T) {
	a, sender := readyApp(t)
	a.typeText("/goal ")
	a.respond(t, sender, `"result":{"goals":[{"name":"ship"}]}`)
	count := len(sender.commands)
	a.typeText("s")
	if len(a.state.GoalTemplates) != 1 || len(sender.commands) != count {
		t.Fatal(a.state.GoalTemplates, sender.commands)
	}
}
