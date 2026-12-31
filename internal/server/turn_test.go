package server

import (
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// Commands that arrive while a turn runs must be answered before it ends.
func TestServerAnswersDuringTurn(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[{"reply":{"text":"hello"},"delay_ms":2000},{"reply":{"text":"steered"}}]`)
	send := func(id string, command protocol.Command) {
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	}
	send("1", protocol.InitializeCommand{Version: 1})
	initialized, _ := readTestFrame(t, output)["result"].(map[string]any)
	state, _ := initialized["state"].(map[string]any)
	session, _ := state["session"].(string)
	send("2", protocol.PromptCommand{Text: "hi"})
	accepted, _ := readTestFrame(t, output)["result"].(map[string]any)
	turn, _ := accepted["turn_id"].(string)
	send("3", protocol.GetSettingsCommand{})
	send("4", protocol.ListModelsCommand{})
	send("5", protocol.SetModeCommand{Mode: "plan"})
	send("6", protocol.NewSessionCommand{})
	send("7", protocol.SteerCommand{SteeringInput: protocol.SteeringInput{Session: session, TurnID: turn, ID: "s1", Text: "also"}})
	replies := map[string]map[string]any{}
	started := time.Now()
	for len(replies) < 5 {
		frame := readTestFrame(t, output)
		if event, _ := frame["params"].(map[string]any); event["event"] == "turn_finished" {
			t.Fatalf("turn ended before all replies: got %d after %v", len(replies), time.Since(started))
		}
		if id, ok := frame["id"].(string); ok {
			replies[id] = frame
		}
	}
	if result, _ := replies["5"]["result"].(map[string]any); result["deferred"] != false {
		t.Fatalf("set_mode did not apply at once: %v", replies["5"])
	}
	if replies["6"]["error"] == nil {
		t.Fatalf("new_session was not refused: %v", replies["6"])
	}
	if replies["7"]["error"] != nil {
		t.Fatalf("steering an early turn failed: %v", replies["7"])
	}
}
