package server

import (
	"bufio"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func liveRouteConfig(t *testing.T) harness.Config {
	t.Helper()
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(root, "state"), "none"
	config.DelegationEnabled = false
	return config
}

func routeServer(t *testing.T, config harness.Config) (*Server, io.WriteCloser, *bufio.Reader, map[string]any) {
	t.Helper()
	server, input, output, _ := serveTestApplication(t, config)
	initialized := result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	return server, input, output, initialized["state"].(map[string]any)
}

func TestUnpinningPublishesTheNextDefaultModel(t *testing.T) {
	for name, duringTurn := range map[string]bool{"idle": false, "during a turn": true} {
		t.Run(name, func(t *testing.T) {
			// The provider accepts connections and never answers.
			listener, err := net.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			defer testutil.Close(t, listener)
			endpoint := "http://" + listener.Addr().String() + "/v1"
			config := liveRouteConfig(t)
			kind, model := models.OpenAI, "pinned-model"
			config.Endpoint, config.Provider, config.Model = &endpoint, &kind, &model
			config.PinnedModel = &harness.RoleRoute{Provider: kind, Model: model}
			config.DefaultModels = &harness.DefaultModels{
				Primary:   &harness.DefaultModel{Provider: models.OpenCodeGo, Model: "primary-model"},
				Secondary: &harness.DefaultModel{Provider: models.OpenCode, Model: "secondary-model"},
			}
			if err := os.MkdirAll(config.StateDir, 0o700); err != nil {
				t.Fatal(err)
			}
			store := harness.CredentialStore(config.StateDir)
			accounts := map[string]models.Account{}
			for provider, key := range map[string]string{"opencode-go": "primary-test-key", "opencode": "secondary-test-key", "openai-api": "pinned-test-key"} {
				if accounts[provider], err = store.AddAccount(provider, models.NewAPIKey(key), nil); err != nil {
					t.Fatal(err)
				}
			}
			if err := store.MarkQuota("opencode-go", accounts["opencode-go"].ID, uint64(time.Now().Unix())); err != nil {
				t.Fatal(err)
			}
			_, input, output, _ := routeServer(t, config)
			settings := result(t, call(t, input, output, "settings", protocol.GetSettingsCommand{}))
			if duringTurn {
				result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "Hold this turn"}))
			}
			sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "apply", Command: protocol.ApplySettingsCommand{
				Update: protocol.SettingsUpdate{Revision: revision(settings), Changes: changes("pinned_model", "null")}}})
			replied, resolved := false, false
			for !replied || !resolved {
				frame := readTestFrame(t, output)
				if params, _ := frame["params"].(map[string]any); params["event"] == "state" {
					snapshot := params["data"].(map[string]any)["snapshot"].(map[string]any)
					if snapshot["model"] == "secondary-model" && snapshot["provider"] == "opencode" {
						resolved = true
					} else if snapshot["model"] != "pinned-model" {
						t.Fatal(snapshot["provider"], snapshot["model"])
					}
				}
				if frame["id"] != "apply" {
					continue
				}
				applied := result(t, frame)
				replied = true
				if !duringTurn && !resolved {
					t.Fatal("the state must precede the save reply")
				}
				if duringTurn {
					if applied["deferred"] != true || resolved {
						t.Fatal("the running turn must keep the pinned model", applied["deferred"], resolved)
					}
					sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "cancel", Command: protocol.CancelCommand{}})
				}
			}
		})
	}
}

func TestSelectedModelStaysInItsSession(t *testing.T) {
	config := liveRouteConfig(t)
	server, input, output, state := routeServer(t, config)
	if state["provider"] != nil || state["model"] != nil || state["route_role"] != "none" {
		t.Fatal(state["provider"], state["model"], state["route_role"])
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "select",
		Command: protocol.SelectModelCommand{Provider: "openai", Model: "gpt-4.1"}})
	published := false
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "state" {
			snapshot := params["data"].(map[string]any)["snapshot"].(map[string]any)
			published = published || snapshot["model"] == "gpt-4.1" && snapshot["provider"] == "openai"
		}
		if frame["id"] == "select" {
			if selected := result(t, frame); selected["provider"] != "openai" || selected["model"] != "gpt-4.1" || !published {
				t.Fatal(selected["provider"], selected["model"], published)
			}
			break
		}
	}
	route := "claude/claude-sonnet-4-6"
	if fallback := result(t, call(t, input, output, "fallback", protocol.SetFallbackCommand{Route: &route})); fallback["fallback"] != route {
		t.Fatal(fallback)
	}
	session := server.app.SessionID()
	data, err := os.ReadFile(filepath.Join(config.StateDir, "config.yml"))
	if err != nil || !strings.Contains(string(data), "claude-sonnet-4-6") {
		t.Fatal(string(data), err)
	}
	persisted, err := harness.LoadConfig(filepath.Join(config.StateDir, "config.yml"))
	if err != nil || persisted.Provider != nil || persisted.Model != nil || persisted.PinnedModel != nil ||
		persisted.Fallback == nil || persisted.Fallback.Model != "claude-sonnet-4-6" {
		t.Fatal(persisted.Provider, persisted.Model, persisted.PinnedModel, persisted.Fallback, err)
	}
	result(t, call(t, input, output, "stop", protocol.ShutdownCommand{}))
	persisted.Workspace, persisted.StateDir, persisted.Backend = config.Workspace, config.StateDir, "none"
	var reopened Application
	for range 200 {
		if reopened, err = openTestApplication(persisted, &session); err == nil {
			break
		}
		time.Sleep(10 * time.Millisecond) // the stopped server releases the journal
	}
	if err != nil {
		t.Fatal(err)
	}
	app := reopened.(*harness.Application)
	defer testutil.Close(t, app)
	snapshot := app.Snapshot()
	if snapshot["provider"] != "openai" || snapshot["model"] != "gpt-4.1" ||
		snapshot["fallback"] != route || snapshot["route_role"] != "custom" {
		t.Fatal(snapshot["provider"], snapshot["model"], snapshot["fallback"], snapshot["route_role"])
	}
}
