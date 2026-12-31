package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func (a *app) enter(text string) {
	a.editor.Clear()
	for _, c := range text {
		a.editor.Insert(c)
	}
	a.submit()
}

func (a *app) respond(t *testing.T, sender *recordingSender, body string) {
	t.Helper()
	frame := `{"id":"` + strconv.Itoa(len(sender.commands)) + `",` + body + `}`
	if err := a.server(ServerMessage{Frame: jsontext.Value(frame)}); err != nil {
		t.Fatal(err)
	}
}

func readyApp(t *testing.T) (*app, *recordingSender) {
	a, sender := testApp(t)
	a.settingsAsked = true
	a.state.Capabilities = map[string]bool{"exec": true}
	a.state.Snapshot["reasoning_efforts"] = jsontext.Value(`["low","high"]`)
	a.state.Snapshot["reasoning_effort"] = jsontext.Value(`"low"`)
	return a, sender
}

func TestCommandsSendTheirRequests(t *testing.T) {
	high, off := "high", "none"
	lax, none := "lax", "none"
	for text, want := range map[string]protocol.Command{
		"/new":                     protocol.NewSessionCommand{},
		"/resume abc":              protocol.ResumeCommand{Session: "abc"},
		"/thinking":                protocol.SetThinkingCommand{Effort: &high},
		"/thinking off":            protocol.SetThinkingCommand{Effort: &off},
		"/thinking default":        protocol.SetThinkingCommand{},
		"/model openai gpt":        protocol.SelectModelCommand{Provider: "openai", Model: "gpt"},
		"/mode act":                protocol.SetModeCommand{Mode: "exec"},
		"/approval-policy":         protocol.SetApprovalPolicyCommand{},
		"/approval-policy lax":     protocol.SetApprovalPolicyCommand{Mode: &lax},
		"/approval-policy profile": protocol.ApprovalProfileCommand{},
		"/sandbox none":            protocol.SetSandboxCommand{Backend: &none},
		"/sandbox default":         protocol.SetSandboxCommand{Reset: true},
		"/delegate":                protocol.SetDelegationCommand{},
		"/adhd":                    protocol.SetAdhdCommand{Enabled: true},
		"/compact":                 protocol.CompactCommand{},
		"/storage clean":           protocol.CleanStorageCommand{},
		"/session delete":          protocol.DeleteSessionCommand{Session: "s1"},
		"/rewind 2":                protocol.RewindSessionCommand{Session: "s1", Page: 2},
		"/exec ls -l":              protocol.ExecCommand{Command: "ls -l"},
		"!ls":                      protocol.ExecCommand{Command: "ls"},
		"//new":                    protocol.NewSessionCommand{},
		"what changed /btw":        protocol.BtwCommand{Text: "what changed"},
		"/request add it":          protocol.RequestCommand{Text: "add it"},
	} {
		a, sender := readyApp(t)
		a.enter(text)
		if fmt.Sprintf("%#v", deref(sender.last())) != fmt.Sprintf("%#v", deref(want)) {
			t.Errorf("%q sent %#v, notes %v", text, sender.last(), a.state.Notes)
		}
		if a.editor.Text() != "" {
			t.Errorf("%q kept the draft", text)
		}
	}
}

// deref prints pointer fields by value.
func deref(command protocol.Command) string {
	if command == nil {
		return "nil"
	}
	data, err := json.Marshal(command)
	if err != nil {
		return err.Error()
	}
	return command.Method() + string(data)
}

func TestCommandUsageErrorsSendNothing(t *testing.T) {
	for _, text := range []string{
		"/new x", "/mode up", "/sandbox vm", "/rewind 0", "/btw", "/request", "/exec",
		"/send-queue", "/branch a/b", "/resume a b", "/tree x", "/session nope",
	} {
		a, sender := readyApp(t)
		a.enter(text)
		if len(sender.commands) != 0 || a.editor.Text() != text || len(a.state.Notes) == 0 {
			t.Error(text, sender.commands, a.state.Notes)
		}
	}
	a, sender := readyApp(t)
	a.state.Busy = true
	a.enter("/new")
	if len(sender.commands) != 0 {
		t.Fatal("command during a turn")
	}
}

func TestCommandRepliesUpdateState(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/mode plan")
	a.respond(t, sender, `"result":{"deferred":true}`)
	if stringValue(a.state.Snapshot["mode"]) != "" || !strings.Contains(a.text(), "current turn ends") {
		t.Fatal(a.text())
	}
	a.enter("/mode plan")
	a.respond(t, sender, `"result":{"mode":"plan"}`)
	if stringValue(a.state.Snapshot["mode"]) != "plan" || !strings.Contains(a.text(), "Tool mode: PLAN.") {
		t.Fatal(a.text())
	}
	a.enter("/delegate on")
	a.respond(t, sender, `"error":{"message":"not here"}`)
	if !strings.Contains(a.text(), "Not here.") {
		t.Fatal(a.text())
	}
	a.enter("/compact")
	if !a.state.IsCompacting() {
		t.Fatal("no compaction state")
	}
	a.respond(t, sender, `"result":{"compacted":true,"through":3}`)
	if a.state.IsCompacting() || !strings.Contains(a.text(), "through page 3") {
		t.Fatal(a.text())
	}
	a.enter("/session")
	if !strings.Contains(a.text(), "Session: s1") {
		t.Fatal(a.text())
	}
	a.enter("/request do it")
	a.respond(t, sender, `"error":{"message":"refused"}`)
	if a.editor.Text() != "/request do it" || a.state.Busy {
		t.Fatal(a.editor.Text())
	}
}

func TestQueuedFollowUpsWaitForTheTurn(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/send-queue always")
	a.enter("first")
	a.enter("second")
	a.enter("third")
	if len(a.state.Queued) != 2 || len(sender.commands) != 1 {
		t.Fatal(a.state.Queued, sender.commands)
	}
	a.press(tcell.KeyUp, tcell.ModAlt)
	if a.editor.Text() != "third" || len(a.state.Queued) != 1 {
		t.Fatal(a.editor.Text())
	}
	a.editor.Clear()
	a.background()
	if len(sender.commands) != 1 {
		t.Fatal("sent during the turn")
	}
	a.respond(t, sender, `"result":{"accepted":true,"turn_id":"t1"}`)
	a.state.Busy = false
	a.background()
	if got, ok := sender.last().(protocol.PromptCommand); !ok || got.Text != "second" || len(a.state.Queued) != 0 {
		t.Fatal(sender.commands)
	}
}

func TestHistoryAndNavigationReadPages(t *testing.T) {
	a, sender := readyApp(t)
	a.state.Snapshot["messages"] = jsontext.Value(`[1]`)
	a.background()
	a.background()
	if len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
	if read, ok := sender.last().(protocol.ReadInteractionCommand); !ok || !read.Tail || read.Index != nil {
		t.Fatal(sender.last())
	}
	a.press(tcell.KeyLeft, tcell.ModAlt)
	if read, ok := sender.last().(protocol.ReadInteractionCommand); !ok || read.Direction != -1 {
		t.Fatal(sender.commands)
	}
}

func TestBranchAsksBeforeItMovesQueuedWork(t *testing.T) {
	a, sender := readyApp(t)
	a.state.Snapshot["page"] = jsontext.Value(`{"index":1}`)
	a.state.Queued = []QueuedPrompt{NewQueuedPrompt("later", nil)}
	a.state.Busy = true
	before := len(sender.commands)
	a.enter("/branch")
	if a.confirm == nil || len(sender.commands) != before || !strings.Contains(a.confirm.prompt, "1 queued follow-up(s) will move") {
		t.Fatal(a.confirm, a.text())
	}
	a.press(tcell.KeyEscape, 0)
	if a.confirm != nil || len(sender.commands) != before || len(a.state.Queued) != 1 {
		t.Fatal("Escape did not keep the session")
	}
	a.cancelTurn()
	if len(a.state.Queued) != 0 {
		t.Fatal("a cancel kept the queued follow-ups")
	}
}
