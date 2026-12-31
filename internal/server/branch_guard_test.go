package server

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestBranchAndRewindWaitForALogin(t *testing.T) {
	config := liveRouteConfig(t)
	server, input, output, _ := routeServer(t, config)
	session := server.app.SessionID()
	result(t, call(t, input, output, "login", protocol.LoginCommand{Provider: "openai"}))
	for id, command := range map[string]protocol.Command{
		"rewind": protocol.RewindSessionCommand{Session: session, Page: 1},
		"branch": protocol.BranchSessionCommand{Session: session, Page: 1},
	} {
		if got := call(t, input, output, id, command); !strings.Contains(errorText(got), "login") {
			t.Fatal(id, got)
		}
	}
	result(t, call(t, input, output, "cancel", protocol.LoginCancelCommand{}))
	got := call(t, input, output, "after", protocol.RewindSessionCommand{Session: session, Page: 1})
	if strings.Contains(errorText(got), "login") {
		t.Fatal(got)
	}
}

func TestBranchAndRewindWaitForTheTurn(t *testing.T) {
	server, input, output := selectionServer(t)
	session := server.app.SessionID()
	for id, command := range map[string]protocol.Command{
		"rewind": protocol.RewindSessionCommand{Session: session, Page: 1},
		"branch": protocol.BranchSessionCommand{Session: session, Page: 1},
	} {
		if got := call(t, input, output, id, command); got["error"] == nil {
			t.Fatal(id, got)
		}
	}
	tree := result(t, call(t, input, output, "tree", protocol.SessionTreeCommand{Session: session}))
	if status := tree["branches"].([]any)[0].(map[string]any)["status"]; status != "active" {
		t.Fatal(status)
	}
	cancelTurn(t, input, output)
}
