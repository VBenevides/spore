package server

import (
	"maps"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestSteeringIsScopedIdempotentAndAppliesAfterTheTool(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[
		{"reply":{"text":"working","tool_calls":[{"id":"one","name":"bash","arguments":{"command":"while [ ! -e release ]; do sleep .01; done; printf done","timeout_ms":3000}}]}},
		{"reply":{"text":"final"}}]`)
	config := server.app.Config()
	initialized := result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	session := initialized["state"].(map[string]any)["session"].(string)
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "work"}))
	turn := ""
	for turn == "" {
		if params, _ := readTestFrame(t, output)["params"].(map[string]any); params["event"] == "tool_started" {
			turn, _ = params["turn_id"].(string)
		}
	}
	steer := func(id, selected, key, text string) map[string]any {
		return call(t, input, output, id, protocol.SteerCommand{SteeringInput: protocol.SteeringInput{
			Session: selected, TurnID: turn, ID: key, Text: text}})
	}
	if steer("wrong", "other", "steering-one", "Keep interface")["error"] == nil {
		t.Fatal("another session was steered")
	}
	admitted := result(t, steer("first", session, "steering-one", "Keep interface"))
	if !maps.Equal(admitted, map[string]any{"id": "steering-one", "queued": true, "applied": false}) {
		t.Fatal(admitted)
	}
	result(t, steer("duplicate", session, "steering-one", "Keep interface"))
	if steer("changed", session, "steering-one", "Different text")["error"] == nil {
		t.Fatal("a changed duplicate was accepted")
	}
	if err := os.WriteFile(filepath.Join(config.Workspace, "release"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	applied, finished, outcome := 0, false, false
	for !finished {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		switch params["event"] {
		case "tool_finished":
			outcome = true
		case "steering_applied":
			if !outcome {
				t.Fatal("steering applied before the tool finished")
			}
			applied++
		case "turn_finished":
			finished = true
		}
	}
	if applied != 1 || steer("late", session, "late", "late")["error"] == nil {
		t.Fatal("applied:", applied)
	}
	records, err := harness.ReadLiveRecords(config.StateDir, session)
	if err != nil {
		t.Fatal(err)
	}
	journal := joined(records)
	if strings.Count(journal, `"type":"steering"`) != 1 || strings.Index(journal, `"type":"steering"`) < strings.Index(journal, `"role":"tool"`) {
		t.Fatal(journal)
	}
	state := result(t, call(t, input, output, "state", protocol.StateCommand{}))
	found := false
	for _, m := range state["messages"].([]any) {
		message := m.(map[string]any)
		text, _ := message["text"].(string)
		found = found || message["role"] == "user" && strings.Contains(text, "Keep interface")
	}
	if !found || state["page_count"] != float64(1) {
		t.Fatal(found, state["page_count"])
	}
}
