package server

import (
	"bufio"
	"io"
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// runningTurn starts a turn that stays active until it is cancelled.
func runningTurn(t *testing.T) (io.Writer, *bufio.Reader, harness.Config) {
	t.Helper()
	root := t.TempDir()
	script := filepath.Join(root, "script.json")
	if err := os.WriteFile(script, []byte(`[{"delay_ms":30000,"reply":{"text":"done","tool_calls":[],"stop_reason":"stop","usage":{"input_tokens":7,"output_tokens":3}}}]`), 0o600); err != nil {
		t.Fatal(err)
	}
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir = t.TempDir(), filepath.Join(root, "state")
	config.Script, config.Backend, config.DelegationEnabled = &script, "none", false
	_, input, output, _ := serveTestApplication(t, config)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	if got := result(t, call(t, input, output, "start", protocol.PromptCommand{Text: "keep running"})); got["accepted"] != true {
		t.Fatal(got)
	}
	nextEvent(t, output, "page_state")
	return input, output, config
}

func TestTogglesDuringATurn(t *testing.T) {
	input, output, config := runningTurn(t)
	next := 0
	run := func(command protocol.Command) map[string]any {
		t.Helper()
		next++
		return call(t, input, output, "c"+string(rune('a'+next)), command)
	}
	state := func() map[string]any { return result(t, run(protocol.StateCommand{})) }
	// deferred runs a command and checks whether it waits for the turn end.
	deferred := func(command protocol.Command, want bool) {
		t.Helper()
		if got := result(t, run(command)); got["deferred"] != want {
			t.Fatalf("%T: %v", command, got)
		}
	}
	saved := func() harness.Config {
		t.Helper()
		loaded, err := harness.LoadConfig(filepath.Join(config.StateDir, "config.yml"))
		if err != nil {
			t.Fatal(err)
		}
		return loaded
	}

	deferred(protocol.SetAdhdCommand{Enabled: true}, true)
	if !saved().ADHD || state()["adhd"] != false {
		t.Fatal("the value is saved now and applies after the turn")
	}
	for _, mode := range []string{"plan", "exec"} {
		deferred(protocol.SetModeCommand{Mode: mode}, false)
		if got := state()["mode"]; got != mode || string(saved().Mode) != mode {
			t.Fatal("mode", got, saved().Mode)
		}
	}
	deferred(protocol.SetApprovalPolicyCommand{Mode: new("strict")}, false)
	deferred(protocol.SetApprovalPolicyCommand{Mode: new("off")}, true)
	if got := state()["approval_policy"]; got != "strict" {
		t.Fatal("the running turn keeps the stricter policy", got)
	}
	for _, enabled := range []bool{true, false} {
		deferred(protocol.SetDelegationCommand{Enabled: new(enabled)}, true)
		if saved().DelegationEnabled != enabled {
			t.Fatal("delegation is not saved", enabled)
		}
	}
	if run(protocol.SetFallbackCommand{Route: new("nowhere/some-model")})["error"] == nil {
		t.Fatal("accepted a bad fallback")
	}
	deferred(protocol.SetFallbackCommand{Route: new("claude/claude-sonnet-4-6")}, true)
	loaded := saved()
	if defaults := loaded.EffectiveDefaultModels(); defaults.Secondary == nil || defaults.Secondary.Model != "claude-sonnet-4-6" {
		t.Fatal("the fallback is not saved", defaults.Secondary)
	}

	listed := result(t, run(protocol.ListSessionsCommand{}))["sessions"].([]any)
	current := false
	for _, session := range listed {
		current = current || session.(map[string]any)["current"] == true
	}
	if !current {
		t.Fatal("the live session is not listed", listed)
	}
	if run(protocol.GoalResumeCommand{})["error"] == nil {
		t.Fatal("goal resume started a second turn")
	}
	// Every refused or deferred command keeps the turn alive.
	for _, command := range []protocol.Command{
		protocol.SelectModelCommand{Provider: "scripted", Model: "invalid"},
		protocol.SelectAccountCommand{Provider: "openai-api", AccountID: "missing"},
		protocol.NewSessionCommand{}, protocol.CompactCommand{},
	} {
		run(command)
		if state()["active_turn"] == nil {
			t.Fatalf("%T ended the turn", command)
		}
	}
	snapshot := state()
	if snapshot["page_count"] != float64(1) {
		t.Fatal("the running turn is not tracked", snapshot["page_count"])
	}
	page := snapshot["page"].(map[string]any)
	result(t, run(protocol.SetFavoriteCommand{FavoriteUpdate: protocol.FavoriteUpdate{
		Session: snapshot["session"].(string), PromptID: uint64(page["prompt_id"].(float64)), Favorite: true}}))

	if got := result(t, run(protocol.CancelCommand{})); got["requested"] != true {
		t.Fatal(got)
	}
	nextEvent(t, output, "turn_finished")
	after := state()
	if after["adhd"] != true || after["mode"] != "exec" || after["approval_policy"] != "off" ||
		after["fallback"] != "claude/claude-sonnet-4-6" {
		t.Fatal("after the turn", after["adhd"], after["mode"], after["approval_policy"], after["fallback"])
	}
	if got := harness.LoadApprovalMode(config.StateDir); got != "off" {
		t.Fatal("saved policy", got)
	}
}

func TestIdleTogglesAreSaved(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	state := server.app.Config().StateDir
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	result(t, call(t, input, output, "1", protocol.SetAdhdCommand{Enabled: true}))
	result(t, call(t, input, output, "2", protocol.SetModeCommand{Mode: "plan"}))
	saved, err := harness.LoadConfig(filepath.Join(state, "config.yml"))
	if err != nil || !saved.ADHD || saved.Mode != "plan" {
		t.Fatal(saved.ADHD, saved.Mode, err)
	}
}
