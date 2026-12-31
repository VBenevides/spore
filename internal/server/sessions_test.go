package server

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestServerSessionCommands(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[{"reply":{"text":"one"}},{"reply":{"text":"two"}}]`)
	next := 0
	// call returns the reply of one request and skips notifications.
	call := func(command protocol.Command) (map[string]any, string) {
		t.Helper()
		next++
		id := string(rune('a' + next))
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
		for {
			frame := readTestFrame(t, output)
			// A request that fails validation is answered without its id.
			if frame["id"] != id && frame["error"] == nil {
				continue
			}
			result, _ := frame["result"].(map[string]any)
			failure, _ := frame["error"].(map[string]any)
			message, _ := failure["message"].(string)
			return result, message
		}
	}
	ok := func(command protocol.Command) map[string]any {
		t.Helper()
		result, message := call(command)
		if message != "" {
			t.Fatalf("%s: %s", command.Method(), message)
		}
		return result
	}
	prompt := func(text string) {
		t.Helper()
		ok(protocol.PromptCommand{Text: text})
		for readTestFrame(t, output)["id"] != nil {
		}
		for {
			frame := readTestFrame(t, output)
			if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
				return
			}
		}
	}
	rows := func(command protocol.Command) []any {
		t.Helper()
		sessions, _ := ok(command)["sessions"].([]any)
		return sessions
	}
	initialized := ok(protocol.InitializeCommand{Version: 1})
	state, _ := initialized["state"].(map[string]any)
	first, _ := state["session"].(string)
	prompt("first question")

	second, _ := ok(protocol.NewSessionCommand{})["session"].(string)
	if second == "" || second == first {
		t.Fatalf("new session %q after %q", second, first)
	}
	// The empty new session is not listed.
	listed := rows(protocol.ListSessionsCommand{})
	if len(listed) != 1 {
		t.Fatalf("sessions: %v", listed)
	}
	row, _ := listed[0].(map[string]any)
	if row["id"] != first || row["preview"] != "first question" || row["pages"] != 1.0 ||
		row["messages"] != 2.0 || row["current"] != false {
		t.Fatalf("row: %v", row)
	}

	if _, message := call(protocol.ResumeCommand{Session: "missing"}); message != "session does not exist" {
		t.Fatalf("resume missing: %q", message)
	}
	if _, message := call(protocol.DeleteSessionCommand{Session: first}); message != "stale delete session identity" {
		t.Fatalf("stale delete: %q", message)
	}
	if got := ok(protocol.ResumeCommand{Session: first})["session"]; got != first {
		t.Fatalf("resumed %v", got)
	}
	tree := ok(protocol.SessionTreeCommand{Session: first})
	if len(tree) == 0 {
		t.Fatal("empty session tree")
	}
	forked := ok(protocol.BranchSessionCommand{Session: first, Page: 1})
	branch, _ := forked["branch"].(map[string]any)
	if branch["source"] != first || branch["session"] != forked["session"] || forked["session"] == first {
		t.Fatalf("branch: %v", forked["branch"])
	}

	// Deleting the active session moves to a new one; restore brings it back.
	forkID, _ := forked["session"].(string)
	escape, absent := "../escape", "absent"
	for _, command := range []protocol.Command{
		protocol.DeleteSessionCommand{Session: forkID, Target: &escape},
		protocol.DeleteSessionCommand{Session: forkID, Target: &absent},
		protocol.DeleteSessionCommand{Session: "wrong", Target: &first},
		protocol.RestoreSessionCommand{Session: escape},
	} {
		if _, message := call(command); message == "" {
			t.Fatalf("accepted %+v", command)
		}
	}
	deleted := ok(protocol.DeleteSessionCommand{Session: forkID, Target: &first})
	if deleted["trashed"] != first || deleted["session"] != forkID {
		t.Fatalf("delete idle: %v %v", deleted["trashed"], deleted["session"])
	}
	if _, message := call(protocol.ResumeCommand{Session: first}); !strings.Contains(message, "trash") {
		t.Fatal("resumed a trashed session", message)
	}
	if trashed := rows(protocol.ListSessionTrashCommand{}); len(trashed) != 1 {
		t.Fatalf("trash: %v", trashed)
	}
	ok(protocol.RestoreSessionCommand{Session: first})
	ok(protocol.ResumeCommand{Session: first})
	active := ok(protocol.DeleteSessionCommand{Session: first})
	if active["session"] == first || active["trashed"] != first {
		t.Fatalf("delete active: %v", active["session"])
	}
}
