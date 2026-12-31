package server

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestIdleCommandsDuringATurn(t *testing.T) {
	_, input, output := sideServer(t, `[{"reply":{"text":"held"},"delay_ms":20000}]`)
	settings := result(t, call(t, input, output, "settings", protocol.GetSettingsCommand{}))
	turn := result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "hold the turn"}))["turn_id"]
	btw := result(t, call(t, input, output, "btw", protocol.BtwCommand{Text: "side question"}))
	if btw["accepted"] != true || btw["detached"] != true || btw["deferred"] != nil {
		t.Fatal(btw)
	}
	for key, command := range map[string]protocol.Command{
		"accounts": protocol.UsageCommand{},
		"jobs":     protocol.ListJobsCommand{},
		"entries":  protocol.GetSettingsCommand{},
		"models":   protocol.ListModelsCommand{},
	} {
		got := result(t, call(t, input, output, "monitor-"+key, command))
		if _, ok := got[key].([]any); !ok {
			t.Fatal(command.Method(), got)
		}
	}
	listed := result(t, call(t, input, output, "monitor-logins", protocol.ListAccountsCommand{}))
	if _, ok := listed["accounts"].([]any); !ok {
		t.Fatal(listed)
	}
	applied := result(t, call(t, input, output, "apply", protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{
		Revision: revision(settings), Changes: changes("mode", `"plan"`),
	}}))
	if state := result(t, call(t, input, output, "s1", protocol.StateCommand{})); applied["deferred"] != true || state["mode"] != "exec" {
		t.Fatal(applied["deferred"], state["mode"])
	}
	if closed := result(t, call(t, input, output, "picker", protocol.LoginCancelCommand{})); closed["requested"] != false {
		t.Fatal("closing a picker cancelled something", closed)
	}
	for _, command := range []protocol.Command{
		protocol.CompactCommand{}, protocol.NewSessionCommand{}, protocol.RequestCommand{Text: "document request"},
	} {
		reply := call(t, input, output, command.Method(), command)
		failure, _ := reply["error"].(map[string]any)
		if failure["code"] != float64(-32000) || failure["message"] == "" || reply["result"] != nil {
			t.Fatal(command.Method(), reply)
		}
	}
	if state := result(t, call(t, input, output, "s2", protocol.StateCommand{})); state["active_turn"] == nil {
		t.Fatal("the turn ended", state)
	}
	result(t, call(t, input, output, "cancel", protocol.CancelCommand{}))
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] != "turn_finished" || params["turn_id"] != turn {
			continue
		}
		if status := params["data"].(map[string]any)["status"]; status != "cancelled" {
			t.Fatal(status)
		}
		break
	}
	if state := result(t, call(t, input, output, "s3", protocol.StateCommand{})); state["active_turn"] != nil {
		t.Fatal(state["active_turn"])
	}
}

func TestGoalReplacement(t *testing.T) {
	open := func(t *testing.T, script string) (func(string, protocol.Command) map[string]any, harness.Goals, func(string)) {
		t.Helper()
		server, input, output, _ := startTestServer(t, script)
		result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
		goals, err := harness.SessionGoals(server.app.Config().StateDir, server.app.SessionID())
		if err != nil {
			t.Fatal(err)
		}
		if _, err := goals.Start("old objective", harness.DefaultGoalBudget(), nil); err != nil {
			t.Fatal(err)
		}
		if _, err := goals.RecordTurn(120); err != nil {
			t.Fatal(err)
		}
		if _, err := goals.Pause(); err != nil {
			t.Fatal(err)
		}
		return func(id string, command protocol.Command) map[string]any {
				return call(t, input, output, id, command)
			}, goals,
			func(event string) { nextEvent(t, output, event) }
	}
	for _, command := range []protocol.Command{
		protocol.GoalSetCommand{Objective: "new objective"}, protocol.GoalSelectCommand{Name: "solve"},
	} {
		send, goals, _ := open(t, `[{"reply":{"text":"held"},"delay_ms":20000}]`)
		old := goalState(t, goals)
		current := result(t, send("change", command))
		previous := current["previous_goal"].(map[string]any)
		if previous["id"] != old.ID || previous["objective"] != "old objective" || previous["status"] != "paused" ||
			previous["tokens"] != float64(120) || current["id"] == old.ID || current["status"] != "active" ||
			current["turns"] != float64(0) || current["tokens"] != float64(0) {
			t.Fatal(current)
		}
		saved := goalState(t, goals)
		if current["id"] != saved.ID || current["objective"] != saved.Objective {
			t.Fatal(current, saved)
		}
		if _, ok := command.(protocol.GoalSetCommand); ok && saved.Objective != "new objective" ||
			!ok && !strings.Contains(saved.Objective, "/skill:todo-solver") {
			t.Fatal(saved.Objective)
		}
	}

	send, goals, _ := open(t, `[]`)
	before := goalState(t, goals)
	for i, command := range []protocol.Command{
		protocol.GoalSetCommand{}, protocol.GoalSelectCommand{Name: "missing"},
	} {
		if reply := send(fmt.Sprint("invalid", i), command); reply["error"] == nil {
			t.Fatal(reply)
		}
		if after := goalState(t, goals); after.ID != before.ID || after.Objective != before.Objective || after.Status != before.Status {
			t.Fatal(after)
		}
	}

	send, goals, until := open(t, `[{"reply":{"text":"held"},"delay_ms":20000}]`)
	old := goalState(t, goals)
	result(t, send("prompt", protocol.PromptCommand{Text: "continue old work"}))
	until("turn_started")
	for i, command := range []protocol.Command{
		protocol.GoalSetCommand{Objective: "new objective"}, protocol.GoalSelectCommand{Name: "solve"},
	} {
		failure, _ := send(fmt.Sprint("change", i), command)["error"].(map[string]any)
		message, _ := failure["message"].(string)
		if current := goalState(t, goals); !strings.Contains(message, "a turn is active") || current.ID != old.ID || current.Status != "paused" {
			t.Fatal(message, current)
		}
	}
}

func changes(key, value string) map[string]jsontext.Value {
	return map[string]jsontext.Value{key: jsontext.Value(value)}
}
