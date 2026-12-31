package tui

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

type recordingSender struct {
	commands []protocol.Command
	sent     chan protocol.Command
}

func (r *recordingSender) Send(command protocol.Command) (string, error) {
	r.commands = append(r.commands, command)
	if r.sent != nil {
		r.sent <- command
	}
	return strconv.Itoa(len(r.commands)), nil
}
func (r *recordingSender) FlushPending() error { return nil }

func (r *recordingSender) last() protocol.Command {
	if len(r.commands) == 0 {
		return nil
	}
	return r.commands[len(r.commands)-1]
}

func testApp(t *testing.T) (*app, *recordingSender) {
	t.Helper()
	sender := &recordingSender{}
	a := newApp(viewportScreen(t, 80, 24).Screen, sender, nil)
	a.state.Ready = true
	a.state.Snapshot = map[string]jsontext.Value{"session": jsontext.Value(`"s1"`)}
	// The one-time goal read has its own test.
	a.goalSession = "s1"
	return a, sender
}

func (a *app) typeText(text string) {
	for _, c := range text {
		a.event(tcell.NewEventKey(tcell.KeyRune, c, tcell.ModNone))
	}
}

func (a *app) press(key tcell.Key, mods tcell.ModMask) { a.event(tcell.NewEventKey(key, 0, mods)) }

func (a *app) text() string {
	a.draw()
	return strings.Join(screenText(a.canvas), "\n")
}

func TestAppSubmitsSteersAndCancels(t *testing.T) {
	a, sender := testApp(t)
	a.typeText("hello")
	a.press(tcell.KeyEnter, tcell.ModShift)
	a.typeText("world")
	a.press(tcell.KeyEnter, tcell.ModNone)
	if got, ok := sender.last().(protocol.PromptCommand); !ok || got.Text != "hello\nworld" {
		t.Fatal(sender.commands)
	}
	if !a.state.Busy || a.editor.Text() != "" || !strings.Contains(a.text(), "hello") {
		t.Fatal(a.text())
	}
	a.typeText("more")
	a.press(tcell.KeyEnter, tcell.ModNone)
	if a.editor.Text() != "more" || len(sender.commands) != 1 {
		t.Fatal("steer before the turn started")
	}
	turn := "t1"
	a.state.ActiveTurn = &turn
	a.press(tcell.KeyEnter, tcell.ModNone)
	if got, ok := sender.last().(protocol.SteerCommand); !ok || got.Text != "more" || got.TurnID != "t1" || a.editor.Text() != "" {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyCtrlC, tcell.ModCtrl)
	if _, ok := sender.last().(protocol.CancelCommand); !ok || !a.state.CancellationRequested {
		t.Fatal(sender.commands)
	}
}

func TestAppKeepsRefusedInput(t *testing.T) {
	for _, text := range []string{"/attach " + strings.Repeat("x", 513), "!ls", "fix it\n/new", "/", "/nope"} {
		a, sender := testApp(t)
		a.typeText(text)
		a.press(tcell.KeyEsc, tcell.ModNone)
		a.submit()
		if a.editor.Text() != text || len(sender.commands) != 0 || len(a.state.Notes) == 0 {
			t.Fatal(text, a.editor.Text(), sender.commands)
		}
	}
	a, sender := testApp(t)
	a.typeText("//literal")
	a.submit()
	if got := sender.last().(protocol.PromptCommand); got.Text != "/literal" {
		t.Fatal(got.Text)
	}
}

func TestAppRestoresIdleStateAfterARejectedPrompt(t *testing.T) {
	a, _ := testApp(t)
	a.typeText("hi")
	a.press(tcell.KeyEnter, tcell.ModNone)
	frame := jsontext.Value(`{"id":"1","error":{"message":"no route"}}`)
	if err := a.server(ServerMessage{Frame: frame}); err != nil {
		t.Fatal(err)
	}
	if a.state.Busy || !strings.Contains(a.text(), "No route.") {
		t.Fatal(a.text())
	}
}

func TestAppApprovalKeysAndClicks(t *testing.T) {
	request := func() *protocol.ApprovalRequest {
		return &protocol.ApprovalRequest{Session: "s1", ID: "a", Digest: "d", Name: "bash", Arguments: jsontext.Value(`{}`)}
	}
	for _, test := range []struct {
		key             tcell.Key
		allow, remember bool
	}{
		{tcell.KeyEnter, true, false}, {tcell.KeyEsc, false, false}, {tcell.KeyCtrlA, true, true},
		{tcell.KeyCtrlY, true, false}, {tcell.KeyCtrlN, false, false}, {tcell.KeyCtrlC, false, false},
	} {
		a, sender := testApp(t)
		a.state.Approval = request()
		a.typeText("y")
		if len(sender.commands) != 0 || a.editor.Text() != "" {
			t.Fatal("plain key answered or edited")
		}
		a.press(test.key, tcell.ModNone)
		got, ok := sender.last().(protocol.ApproveToolCommand)
		if !ok || got.Allow != test.allow || got.Remember != test.remember || got.Digest != "d" || a.state.Approval != nil {
			t.Fatal(test, sender.commands)
		}
	}
	a, sender := testApp(t)
	a.state.Approval = request()
	a.draw()
	row, _ := ApprovalChoiceRect(*a.state.ApprovalArea, 2)
	a.event(tcell.NewEventMouse(row.X, row.Y, tcell.Button1, tcell.ModNone))
	if got := sender.last().(protocol.ApproveToolCommand); got.Allow {
		t.Fatal("deny row allowed")
	}
}

func TestAppQuitPasteAndQuestion(t *testing.T) {
	a, sender := testApp(t)
	a.event(tcell.NewEventPaste(true))
	a.typeText("a")
	a.press(tcell.KeyEnter, tcell.ModNone)
	a.typeText("b")
	a.event(tcell.NewEventPaste(false))
	if a.editor.ExpandedText() != "a\nb" || len(sender.commands) != 0 {
		t.Fatal(a.editor.ExpandedText(), sender.commands)
	}
	a.press(tcell.KeyCtrlC, tcell.ModCtrl)
	if a.editor.Text() != "" || a.done {
		t.Fatal("first Ctrl+C must clear")
	}
	for range QuitPressCount {
		a.press(tcell.KeyCtrlC, tcell.ModCtrl)
	}
	if !a.done {
		t.Fatal("no quit")
	}
	a, sender = testApp(t)
	a.state.Question = &QuestionForm{Question: protocol.Question{ID: "q", SessionID: "s1", Text: "Pick", Options: []string{"x", "y"}}}
	if !strings.Contains(a.text(), "not a permission grant") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyDown, tcell.ModNone)
	a.press(tcell.KeyEnter, tcell.ModNone)
	if got, ok := sender.last().(protocol.AnswerQuestionCommand); !ok || len(got.Selections) != 1 || got.Selections[0] != 1 {
		t.Fatal(sender.commands)
	}
}

func TestAppDrawsAtAnySize(t *testing.T) {
	a, _ := testApp(t)
	a.typeText("/")
	screen := a.canvas.Screen.(tcell.SimulationScreen)
	for _, size := range [][2]int{{1, 1}, {3, 4}, {20, 8}, {200, 60}} {
		screen.SetSize(size[0], size[1])
		a.draw()
	}
}

func TestRunInteractiveInitializesSendsAndQuits(t *testing.T) {
	screen := viewportScreen(t, 80, 24).Screen.(tcell.SimulationScreen)
	sender := &recordingSender{sent: make(chan protocol.Command, 8)}
	events := make(chan ServerMessage, 1)
	drafts, err := NewDraftWriter(LoadPersistenceAt(t.TempDir()))
	if err != nil {
		t.Fatal(err)
	}
	defer drafts.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- runInteractive(ctx, screen, sender, events, drafts, nil, NewFrameTiming(false)) }()
	if _, ok := (<-sender.sent).(protocol.InitializeCommand); !ok {
		t.Fatal("no initialize")
	}
	result, err := json.Marshal(map[string]any{"result": map[string]any{
		"version": protocol.Version, "state": map[string]any{"session": "s1", "workspace": "/w"},
	}})
	if err != nil {
		t.Fatal(err)
	}
	events <- ServerMessage{Frame: result}
	for len(events) > 0 {
		time.Sleep(time.Millisecond)
	}
	screen.InjectKey(tcell.KeyRune, 'x', tcell.ModNone)
	screen.InjectKey(tcell.KeyEnter, 0, tcell.ModNone)
	if _, ok := (<-sender.sent).(protocol.GetSettingsCommand); !ok {
		t.Fatal("no settings request")
	}
	if _, ok := (<-sender.sent).(protocol.GoalStatusCommand); !ok {
		t.Fatal("no goal read")
	}
	select {
	case command := <-sender.sent:
		if fmt.Sprintf("%T", command) != "protocol.PromptCommand" {
			t.Fatalf("%T", command)
		}
	case err := <-done:
		t.Fatal(err)
	}
	screen.InjectKey(tcell.KeyCtrlD, 0, tcell.ModCtrl)
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func TestAppReadsPreferencesAndUsesVim(t *testing.T) {
	defer SetActiveTheme(nil)
	a, sender := testApp(t)
	a.state.Ready = false
	state := `{"result":{"version":` + fmt.Sprint(protocol.Version) + `,"state":{"session":"s1"}}}`
	if err := a.server(ServerMessage{Frame: jsontext.Value(state)}); err != nil {
		t.Fatal(err)
	}
	if _, ok := sender.last().(protocol.GetSettingsCommand); !ok {
		t.Fatal(sender.commands)
	}
	reply := `{"id":"1","result":{"entries":[
		{"key":"interface.composer_mode","value":"vim"},
		{"key":"interface.composer_line_numbers","value":true},
		{"key":"interface.footer_details","value":"no"},
		{"key":"interface.status_segments","value":[1,"unknown"]}]}}`
	segments := len(a.state.Preferences.StatusSegments)
	if err := a.server(ServerMessage{Frame: jsontext.Value(reply)}); err != nil {
		t.Fatal(err)
	}
	p := a.state.Preferences
	if !p.Vim || !p.ComposerLineNumbers || !p.FooterDetails || len(p.StatusSegments) != segments || a.vim == nil {
		t.Fatal(p)
	}
	if !strings.Contains(a.text(), "NORMAL") {
		t.Fatal(a.text())
	}
	a.typeText("ihi")
	if a.editor.Text() != "hi" || !strings.Contains(a.text(), "INSERT") {
		t.Fatal(a.editor.Text(), a.text())
	}
	a.press(tcell.KeyEsc, tcell.ModNone)
	a.typeText("x")
	if a.editor.Text() != "h" {
		t.Fatal(a.editor.Text())
	}
	a.press(tcell.KeyEnter, tcell.ModNone)
	if got, ok := sender.last().(protocol.PromptCommand); !ok || got.Text != "h" || a.vim.Mode() != (&Vim{}).Mode() {
		t.Fatal(sender.commands)
	}
}

func TestAppShiftTabCyclesThinking(t *testing.T) {
	for _, press := range []struct {
		key  tcell.Key
		mods tcell.ModMask
	}{{tcell.KeyBacktab, tcell.ModNone}, {tcell.KeyTab, tcell.ModShift}} {
		a, sender := testApp(t)
		a.state.Snapshot["reasoning_efforts"] = jsontext.Value(`["low","high"]`)
		a.state.Snapshot["reasoning_effort"] = jsontext.Value(`"low"`)
		a.typeText("draft")
		a.press(press.key, press.mods)
		got, ok := sender.last().(protocol.SetThinkingCommand)
		if !ok || got.Effort == nil || *got.Effort != "high" || a.editor.Text() != "draft" {
			t.Fatal(sender.commands, a.editor.Text())
		}
	}
}

// Repeated presses must advance before the server answers, and a stale reply
// must not move the level back.
func TestThinkingCycleShowsBeforeTheReply(t *testing.T) {
	a, sender := testApp(t)
	a.state.Snapshot["reasoning_efforts"] = jsontext.Value(`["low","medium","high"]`)
	a.state.Snapshot["reasoning_effort"] = jsontext.Value(`"low"`)
	for _, want := range []string{"medium", "high"} {
		if err := a.command("/thinking"); err != nil {
			t.Fatal(err)
		}
		if got, _ := a.state.thinkingLevel(); got != want || a.state.Notes[len(a.state.Notes)-1] != "Thinking level: "+want+"." {
			t.Fatal(got, a.state.Notes)
		}
	}
	if len(sender.commands) != 2 || len(a.state.View.Entries) != 0 {
		t.Fatal(sender.commands, a.state.View.Entries)
	}
}
