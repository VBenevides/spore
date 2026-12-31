package server

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestExtensionSettingsRoundTripWithoutNetwork(t *testing.T) {
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	config.WebNetwork = false
	_, input, output, done := serveTestApplication(t, config)
	state := result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))["state"].(map[string]any)
	tools := state["tools"].([]any)
	rows := func(snapshot map[string]any, enabled bool) float64 {
		t.Helper()
		found := 0
		for _, value := range snapshot["entries"].([]any) {
			row := value.(map[string]any)
			if key := row["key"]; key == "extensions.typst" || key == "extensions.ouro" {
				found++
				if row["value"] != enabled || row["default"] != true {
					t.Fatal(row)
				}
			}
		}
		if found != 2 {
			t.Fatal("extension rows:", found)
		}
		return snapshot["revision"].(float64)
	}
	revision := rows(result(t, call(t, input, output, "settings", protocol.GetSettingsCommand{})), true)
	rows(result(t, call(t, input, output, "disable", protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{
		Revision: uint64(revision),
		Changes:  map[string]jsontext.Value{"extensions.typst": jsontext.Value("false"), "extensions.ouro": jsontext.Value("false")},
	}})), false)
	refused := call(t, input, output, "install", protocol.InstallExtensionCommand{Name: "typst"})
	if !strings.Contains(errorText(refused), "web network access is off") {
		t.Fatal(refused)
	}
	after := result(t, call(t, input, output, "state", protocol.StateCommand{}))
	if !slices.Equal(after["tools"].([]any), tools) {
		t.Fatal(after["tools"], tools)
	}
	_ = input.Close()
	testutil.Check(t, <-done)
	saved, err := harness.LoadConfig(harness.ConfigPath(config.StateDir))
	if err != nil || saved.Extensions.Typst || saved.Extensions.Ouro {
		t.Fatal(saved.Extensions, err)
	}
}

func TestOldAndNewModeNamesLoad(t *testing.T) {
	for name, mode := range map[string]policy.Mode{"plan": policy.ModePlan, "ask": policy.ModePlan, "exec": policy.ModeExec, "act": policy.ModeExec} {
		var loaded policy.Mode
		if err := loaded.UnmarshalText([]byte(name)); err != nil || loaded != mode {
			t.Fatal(name, loaded, err)
		}
		if parsed, ok := policy.ParseMode(name); !ok || parsed != mode {
			t.Fatal(name, parsed)
		}
	}
}

func TestPlanModeWritesOnlyUnderAgentWork(t *testing.T) {
	write := func(path string) string {
		return `{"reply":{"tool_calls":[{"id":"` + path + `","name":"write","arguments":{"path":"` + path + `","content":"plan"}}]}}`
	}
	server, input, output := planServer(t, `[`+write(".agent-work/notes/plan.md")+`,`+write("src.txt")+`,{"reply":{"text":"done"}}]`)
	runTurn(t, input, output, "turn")
	workspace := server.app.Config().Workspace
	if text, err := os.ReadFile(filepath.Join(workspace, ".agent-work/notes/plan.md")); string(text) != "plan" {
		t.Fatal(string(text), err)
	}
	if _, err := os.Stat(filepath.Join(workspace, "src.txt")); err == nil {
		t.Fatal("PLAN wrote outside .agent-work")
	}
	if got := result(t, call(t, input, output, "delegate", protocol.SetDelegationCommand{Enabled: new(true)})); got["enabled"] != true {
		t.Fatal(got)
	}
}
