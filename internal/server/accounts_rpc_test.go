package server

import (
	"bufio"
	"encoding/json"
	"io"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

var fixtureKeys = []string{"fixture-first-secret", "fixture-second-secret", "fixture-other-secret"}

// accountFixture stores two OpenAI accounts and one Anthropic account.
func accountFixture(t *testing.T, state string) (models.CredentialStore, []string) {
	t.Helper()
	store := harness.CredentialStore(state)
	var ids []string
	for i, provider := range []string{"openai-api", "openai-api", "anthropic"} {
		account, err := store.AddAccount(provider, models.NewAPIKey(fixtureKeys[i]), nil)
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, account.ID)
	}
	return store, ids
}

// exchange returns the reply and the accounts_state events before it. It
// refuses any frame that carries a stored secret.
func exchange(t *testing.T, input io.Writer, output *bufio.Reader, id string, command protocol.Command) (map[string]any, []map[string]any) {
	t.Helper()
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	var events []map[string]any
	for {
		frame := readTestFrame(t, output)
		data, _ := json.Marshal(frame)
		for _, key := range fixtureKeys {
			if strings.Contains(string(data), key) {
				t.Fatal("a secret reached the client", string(data))
			}
		}
		if params, _ := frame["params"].(map[string]any); params["event"] == "accounts_state" {
			events = append(events, params)
		}
		if frame["id"] == id {
			return frame, events
		}
	}
}

func listedAccounts(t *testing.T, frame map[string]any) []map[string]any {
	t.Helper()
	var accounts []map[string]any
	for _, account := range result(t, frame)["accounts"].([]any) {
		accounts = append(accounts, account.(map[string]any))
	}
	return accounts
}

func TestAccountRequestsListSelectAndLogOut(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	store, ids := accountFixture(t, server.app.Config().StateDir)
	if err := store.Select("openai-api", ids[0]); err != nil {
		t.Fatal(err)
	}
	exchange(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	frame, _ := exchange(t, input, output, "list", protocol.ListAccountsCommand{})
	if len(listedAccounts(t, frame)) != 3 {
		t.Fatal(frame)
	}
	missing := "account-ffffffffffffffff"
	for id, command := range map[string]protocol.Command{
		"select-missing": protocol.SelectAccountCommand{Provider: "openai-api", AccountID: missing},
		"logout-missing": protocol.LogoutAccountCommand{Provider: "openai-api", AccountID: missing},
	} {
		if got, _ := exchange(t, input, output, id, command); !strings.Contains(errorText(got), "account does not exist") {
			t.Fatal(id, got)
		}
	}
	selected, _ := exchange(t, input, output, "select", protocol.SelectAccountCommand{Provider: "openai-api", AccountID: ids[1]})
	if result(t, selected)["selected"].(map[string]any)["account_id"] != ids[1] {
		t.Fatal(selected)
	}
	removed, _ := exchange(t, input, output, "logout", protocol.LogoutAccountCommand{Provider: "openai-api", AccountID: ids[1]})
	remaining := listedAccounts(t, removed)
	if len(remaining) != 1 || remaining[0]["account_id"] != ids[0] || remaining[0]["active"] != true {
		t.Fatal(remaining)
	}
	last, _ := exchange(t, input, output, "logout-last", protocol.LogoutAccountCommand{Provider: "openai-api", AccountID: ids[0]})
	if len(listedAccounts(t, last)) != 0 {
		t.Fatal(last)
	}
}

func TestAccountOrderDuringATurn(t *testing.T) {
	for name, readOnly := range map[string]bool{"writable": false, "read only": true} {
		t.Run(name, func(t *testing.T) {
			server, input, output, _ := startTestServer(t, `[{"reply":{"text":"held"},"delay_ms":20000}]`,
				func(config *harness.Config) { config.ReadOnlyHost = readOnly })
			store := harness.CredentialStore(server.app.Config().StateDir)
			var ids []string
			for _, key := range fixtureKeys[:2] {
				account, err := store.AddAccount("openai-api", models.NewAPIKey(key), nil)
				if err != nil {
					t.Fatal(err)
				}
				ids = append(ids, account.ID)
			}
			first := func() string {
				snapshot, err := store.Snapshot()
				if err != nil {
					t.Fatal(err)
				}
				return snapshot.Accounts("openai-api")[0].ID
			}
			exchange(t, input, output, "init", protocol.InitializeCommand{Version: 1})
			result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "hold the turn"}))
			move := protocol.MoveAccountCommand{Provider: "openai-api", AccountID: ids[1], Delta: -1}
			moved, events := exchange(t, input, output, "move", move)
			if readOnly {
				if moved["error"] == nil || len(events) != 0 || first() != ids[0] {
					t.Fatal(moved, events)
				}
			} else {
				if listedAccounts(t, moved)[0]["account_id"] != ids[1] || first() != ids[1] || len(events) != 1 {
					t.Fatal(moved, events)
				}
				move.AccountID = "missing"
				if got, events := exchange(t, input, output, "missing", move); got["error"] == nil || len(events) != 0 {
					t.Fatal(got, events)
				}
			}
			state := result(t, call(t, input, output, "state", protocol.StateCommand{}))
			if state["active_turn"] == nil {
				t.Fatal(state)
			}
			cancelTurn(t, input, output)
		})
	}
}

func TestFinishedLoginPublishesEveryAccount(t *testing.T) {
	config := liveRouteConfig(t)
	server, input, output, _ := routeServer(t, config)
	accountFixture(t, server.app.Config().StateDir)
	challenge, events := exchange(t, input, output, "begin", protocol.LoginCommand{Provider: "openai"})
	if result(t, challenge)["method"] != "api_key" || len(events) != 0 {
		t.Fatal(challenge, events)
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "finish", Command: protocol.LoginCompleteCommand{Input: protocol.NewSensitiveInput("new-openai-secret")}})
	replied, published := false, false
	for !replied || !published {
		frame := readTestFrame(t, output)
		if frame["id"] == "finish" {
			result(t, frame)
			replied = true
		}
		if params, _ := frame["params"].(map[string]any); params["event"] == "accounts_state" {
			data, _ := json.Marshal(params)
			if strings.Contains(string(data), "new-openai-secret") || len(params["data"].(map[string]any)["accounts"].([]any)) != 4 {
				t.Fatal(string(data))
			}
			published = true
		}
	}
}

func TestExecStaysOutOfTheSession(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"model answer"},"delay_ms":1500}]`)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	exec := func(id, marker string) {
		t.Helper()
		result(t, call(t, input, output, id, protocol.ExecCommand{Command: "printf " + marker}))
		nextEvent(t, output, "exec_finished")
	}
	exec("idle", "isolated-idle-marker")
	result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "model question"}))
	exec("live", "isolated-live-marker")
	nextEvent(t, output, "turn_finished")
	journal, err := os.ReadFile(harness.SessionPath(server.app.Config().StateDir, server.app.SessionID()))
	if err != nil || strings.Contains(string(journal), "isolated-") || strings.Contains(string(journal), "exec_intent") ||
		!strings.Contains(string(journal), "model question") {
		t.Fatal(string(journal), err)
	}
}
