package server

import (
	"bufio"
	"encoding/json/jsontext"
	"io"
	"os"
	"slices"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func reloadable(server *Server) {
	config := server.app.Config()
	server.SetReload(func(map[string]jsontext.Value) (func(), error) { return func() {}, nil })
	server.SetReopen(func(resume *string) (Application, error) { return openTestApplication(config, resume) })
}

func applyChange(t *testing.T, input io.Writer, output *bufio.Reader, key, value string) map[string]any {
	t.Helper()
	settings := result(t, call(t, input, output, "get-"+key, protocol.GetSettingsCommand{}))
	return result(t, call(t, input, output, "apply-"+key, protocol.ApplySettingsCommand{
		Update: protocol.SettingsUpdate{Revision: revision(settings), Changes: changes(key, value)}}))
}

func TestEveryProviderRestartsOnABackendChange(t *testing.T) {
	for _, name := range []string{"codex", "claude", "openai", "openai-compatible", "anthropic", "commandcode", "commandcode-sub", "opencode", "opencode-go"} {
		t.Run(name, func(t *testing.T) {
			config := liveRouteConfig(t)
			kind, ok := models.ParseKind(name)
			if !ok {
				t.Fatal("unknown provider")
			}
			model := "selected-model"
			config.Provider, config.Model = &kind, &model
			if kind == models.Compatible {
				endpoint := "http://127.0.0.1:1/v1/chat/completions"
				config.Endpoint = &endpoint
			}
			if err := os.MkdirAll(config.StateDir, 0o700); err != nil {
				t.Fatal(err)
			}
			path := harness.ConfigPath(config.StateDir)
			if err := config.SaveYAML(path); err != nil {
				t.Fatal(err)
			}
			server, input, output, state := routeServer(t, config)
			reloadable(server)
			session := state["session"]
			applyChange(t, input, output, "agent_backend", `"spore-slim"`)
			if keys, _ := nextEvent(t, output, "restarting")["keys"].([]any); !slices.Equal(keys, []any{"agent_backend"}) {
				t.Fatal(keys)
			}
			nextEvent(t, output, "restarted")
			restarted := result(t, call(t, input, output, "again", protocol.InitializeCommand{Version: 1}))
			saved, err := harness.LoadConfig(path)
			if err != nil || saved.Provider == nil || *saved.Provider != kind || saved.Model == nil || *saved.Model != model ||
				saved.AgentBackend.Preset != "spore-slim" || restarted["state"].(map[string]any)["session"] != session {
				t.Fatal(saved.Provider, saved.Model, saved.AgentBackend.Preset, err)
			}
		})
	}
}

func TestOnlyLaunchSettingsRestart(t *testing.T) {
	for name, tc := range map[string]struct {
		key, value string
		restarts   bool
	}{
		"tools": {"tools", `["read"]`, true},
		"mode":  {"mode", `"plan"`, false},
	} {
		t.Run(name, func(t *testing.T) {
			server, input, output, _ := startTestServer(t, `[]`)
			reloadable(server)
			result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
			applyChange(t, input, output, tc.key, tc.value)
			if tc.restarts {
				if keys, _ := nextEvent(t, output, "restarting")["keys"].([]any); !slices.Equal(keys, []any{tc.key}) {
					t.Fatal(keys)
				}
				nextEvent(t, output, "restarted")
				return
			}
			assertNoRestart(t, input, output)
		})
	}
}

// assertNoRestart reads up to the next reply and refuses a restart event.
func assertNoRestart(t *testing.T, input io.Writer, output *bufio.Reader) {
	t.Helper()
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "quiet", Command: protocol.StateCommand{}})
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "restarting" {
			t.Fatal("unexpected restart")
		}
		if frame["id"] == "quiet" {
			return
		}
	}
}

func TestPermissionEditWaitsForJobs(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	reloadable(server)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	session := server.app.SessionID()
	jobs := server.app.Jobs()
	if _, err := jobs.Start(session, "hold", "sleep 30", 60_000, nil); err != nil {
		t.Fatal(err)
	}
	denied := "/a-new-denied-path"
	saved := result(t, call(t, input, output, "edit", protocol.PermissionEditCommand{List: "deny_write", Action: "add", Value: &denied}))
	if saved["permissions"].(map[string]any)["restart_pending"] != true {
		t.Fatal(saved)
	}
	assertNoRestart(t, input, output)
	if _, err := jobs.Cancel(session, "hold"); err != nil {
		t.Fatal(err)
	}
	if keys, _ := nextEvent(t, output, "restarting")["keys"].([]any); !slices.Equal(keys, []any{"permissions.deny_write"}) {
		t.Fatal(keys)
	}
	nextEvent(t, output, "restarted")
}

func TestRejectedAndUnchangedPermissionEditsDoNotRestart(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	reloadable(server)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	empty := ""
	rejected := call(t, input, output, "bad", protocol.PermissionEditCommand{List: "deny_write", Action: "add", Value: &empty})
	if rejected["error"] == nil {
		t.Fatal(rejected)
	}
	lists := result(t, call(t, input, output, "lists", protocol.PermissionListCommand{}))
	row := lists["permissions"].(map[string]any)["deny_write"].([]any)[0].(string)
	index := uint(0)
	unchanged := result(t, call(t, input, output, "same", protocol.PermissionEditCommand{List: "deny_write", Action: "update", Index: &index, Value: &row}))
	if unchanged["permissions"].(map[string]any)["restart_pending"] != false {
		t.Fatal(unchanged)
	}
	assertNoRestart(t, input, output)
}

func TestSavedPrimaryPublishesTheResolvedRoute(t *testing.T) {
	config := liveRouteConfig(t)
	config.DefaultModels = &harness.DefaultModels{}
	_, input, output, _ := routeServer(t, config)
	settings := result(t, call(t, input, output, "settings", protocol.GetSettingsCommand{}))
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "apply", Command: protocol.ApplySettingsCommand{
		Update: protocol.SettingsUpdate{Revision: revision(settings), Changes: map[string]jsontext.Value{
			"default_models.primary": jsontext.Value(`{"provider":"openai","model":"gpt-4.1"}`)}}}})
	resolved := false
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "state" {
			snapshot := params["data"].(map[string]any)["snapshot"].(map[string]any)
			if snapshot["provider"] != "openai" || snapshot["model"] != "gpt-4.1" {
				t.Fatal(snapshot["provider"], snapshot["model"])
			}
			resolved = true
		}
		if frame["id"] == "apply" {
			result(t, frame)
			if !resolved {
				t.Fatal("the state must precede the save reply")
			}
			return
		}
	}
}

// A restart key is read only when an application opens.
func TestRestartOpensANewApplication(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	config := server.app.Config()
	opened := 0
	server.SetReload(func(map[string]jsontext.Value) (func(), error) { return func() {}, nil })
	server.SetReopen(func(resume *string) (Application, error) {
		opened++
		return openTestApplication(config, resume)
	})
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	applyChange(t, input, output, "tools", `["read"]`)
	nextEvent(t, output, "restarted")
	result(t, call(t, input, output, "again", protocol.InitializeCommand{Version: 1}))
	if opened != 1 {
		t.Fatal("applications opened:", opened)
	}
}
