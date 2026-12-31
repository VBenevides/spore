package server

import (
	"encoding/json/jsontext"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestServerPermissionsRestart(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	config := server.app.Config()
	// The request loop only calls these after the first request.
	server.SetReload(func(map[string]jsontext.Value) (func(), error) { return func() {}, nil })
	server.SetReopen(func(resume *string) (Application, error) { return openTestApplication(config, resume) })
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "1", Command: protocol.InitializeCommand{Version: 1}})
	row := "**/private.txt"
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "2",
		Command: protocol.PermissionEditCommand{List: "deny_read", Action: "add", Value: &row}})
	var events []string
	replied := false
	for !replied || len(events) == 0 || events[len(events)-1] != "restarted" {
		frame := readTestFrame(t, output)
		if frame["id"] == "2" {
			permissions := frame["result"].(map[string]any)["permissions"].(map[string]any)
			rows := permissions["deny_read"].([]any)
			if rows[len(rows)-1] != row || permissions["restart_pending"] != true {
				t.Fatalf("edit: %v", permissions)
			}
			replied = true
		}
		if params, _ := frame["params"].(map[string]any); params["event"] == "restarting" || params["event"] == "restarted" {
			events = append(events, params["event"].(string))
			if params["event"] == "restarted" && params["sequence"].(float64) != 1 {
				t.Fatalf("a client counts from one again: %v", params["sequence"])
			}
		}
	}
	if len(events) != 2 {
		t.Fatalf("events %v", events)
	}
	// A client initializes again after a restart.
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "2b", Command: protocol.InitializeCommand{Version: 1}})
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "3", Command: protocol.PermissionListCommand{}})
	for {
		frame := readTestFrame(t, output)
		if frame["id"] == "3" {
			if frame["error"] != nil {
				t.Fatalf("list: %v", frame["error"])
			}
			break
		}
	}
}
