package server

import (
	"encoding/json/jsontext"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

const heldTurn = `[{"reply":{"text":"held"},"delay_ms":20000},{"reply":{"text":"next"}}]`

func revision(settings map[string]any) uint64 {
	value, _ := settings["revision"].(float64)
	return uint64(value)
}

func TestSaveDuringATurnReachesTheNextInteraction(t *testing.T) {
	input, output := startedServer(t, heldTurn)
	settings := result(t, call(t, input, output, "1", protocol.GetSettingsCommand{}))
	before := result(t, call(t, input, output, "2", protocol.StateCommand{}))
	result(t, call(t, input, output, "3", protocol.PromptCommand{Text: "hold the turn"}))
	applied := result(t, call(t, input, output, "4", protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{
		Revision: revision(settings), Changes: map[string]jsontext.Value{"mode": jsontext.Value(`"plan"`)},
	}}))
	message, _ := applied["message"].(string)
	saved := slices.ContainsFunc(applied["entries"].([]any), func(e any) bool {
		entry := e.(map[string]any)
		return entry["key"] == "mode" && entry["value"] == "plan"
	})
	if applied["deferred"] != true || !strings.Contains(message, "next interaction") || !saved {
		t.Fatal(applied["deferred"], message, saved)
	}
	running := result(t, call(t, input, output, "5", protocol.StateCommand{}))
	if running["mode"] != "exec" || running["active_turn"] == nil {
		t.Fatal(running["mode"], running["active_turn"])
	}
	result(t, call(t, input, output, "6", protocol.CancelCommand{}))
	nextEvent(t, output, "turn_finished")
	result(t, call(t, input, output, "7", protocol.PromptCommand{Text: "continue"}))
	after := result(t, call(t, input, output, "8", protocol.StateCommand{}))
	if after["mode"] != "plan" || after["session"] != before["session"] {
		t.Fatal(after["mode"], after["session"], before["session"])
	}
}

func TestRestartWaitsUntilTheTurnEnds(t *testing.T) {
	apply := func(changes map[string]jsontext.Value) func(uint64) protocol.Command {
		return func(revision uint64) protocol.Command {
			return protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{Revision: revision, Changes: changes}}
		}
	}
	denied := "/new-denied-path"
	for name, tc := range map[string]struct {
		command func(uint64) protocol.Command
		keys    []any
	}{
		"setting": {apply(map[string]jsontext.Value{"adhd": jsontext.Value(`true`)}), []any{"adhd"}},
		"backend": {apply(map[string]jsontext.Value{"adhd": jsontext.Value(`true`), "agent_backend": jsontext.Value(`"spore-slim"`)}), []any{"adhd", "agent_backend"}},
		"permission": {func(uint64) protocol.Command {
			return protocol.PermissionEditCommand{List: "deny_write", Action: "add", Value: &denied}
		}, []any{"permissions.deny_write"}},
	} {
		t.Run(name, func(t *testing.T) {
			server, input, output, _ := startTestServer(t, heldTurn)
			config := server.app.Config()
			// The request loop only calls these after the first request.
			server.SetReload(func(map[string]jsontext.Value) (func(), error) { return func() {}, nil })
			server.SetReopen(func(resume *string) (Application, error) { return openTestApplication(config, resume) })
			initialized := result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
			session := initialized["state"].(map[string]any)["session"].(string)
			settings := result(t, call(t, input, output, "1", protocol.GetSettingsCommand{}))
			result(t, call(t, input, output, "2", protocol.PromptCommand{Text: "hold the turn"}))
			applied := result(t, call(t, input, output, "3", tc.command(revision(settings))))
			pending, _ := applied["permissions"].(map[string]any)
			if applied["deferred"] != true && pending["restart_pending"] != true {
				t.Fatal(applied)
			}
			running := result(t, call(t, input, output, "4", protocol.StateCommand{}))
			backend := running["agent_backend"].(map[string]any)["preset"]
			if running["active_turn"] == nil || running["adhd"] != false || backend != "spore-regular" {
				t.Fatal(running["active_turn"], running["adhd"], backend)
			}
			result(t, call(t, input, output, "5", protocol.CancelCommand{}))
			keys, _ := nextEvent(t, output, "restarting")["keys"].([]any)
			if !slices.Equal(keys, tc.keys) {
				t.Fatal(keys)
			}
			nextEvent(t, output, "restarted")
			restarted := result(t, call(t, input, output, "6", protocol.InitializeCommand{Version: 1}))
			if got := restarted["state"].(map[string]any)["session"]; got != session {
				t.Fatal("the restart lost the session", got, session)
			}
		})
	}
}
