package server

import (
	"bufio"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// nextEvent reads frames until one carries the named event.
func nextEvent(t *testing.T, output *bufio.Reader, name string) map[string]any {
	t.Helper()
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == name {
			data, _ := params["data"].(map[string]any)
			return data
		}
	}
}

func startedServer(t *testing.T, script string) (io.WriteCloser, *bufio.Reader) {
	t.Helper()
	_, input, output, _ := startTestServer(t, script)
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	return input, output
}

func TestServerGoalContinues(t *testing.T) {
	input, output := startedServer(t, `[{"reply":{"text":"step one"}},{"reply":{"text":"GOAL_COMPLETE: done"}}]`)
	result(t, call(t, input, output, "1", protocol.GoalSetCommand{Objective: "ship it"}))
	if got := nextEvent(t, output, "notice")["message"]; got != "Goal continued automatically. /goal pause stops it." {
		t.Fatal(got)
	}
	// The unfinished first turn starts the second one, which completes the goal.
	if got := nextEvent(t, output, "notice")["message"]; got != "Goal complete: done" {
		t.Fatal(got)
	}
	status := result(t, call(t, input, output, "2", protocol.GoalStatusCommand{}))
	if status["status"] != "completed" || status["turns"] != float64(1) {
		t.Fatal(status)
	}
}

func TestServerGoalPausesAfterFailure(t *testing.T) {
	input, output := startedServer(t, `[]`)
	result(t, call(t, input, output, "1", protocol.GoalSetCommand{Objective: "ship it"}))
	nextEvent(t, output, "error")
	if got := nextEvent(t, output, "notice")["message"]; got != "Goal paused after a failed turn; /goal resume continues it." {
		t.Fatal(got)
	}
	status := result(t, call(t, input, output, "2", protocol.GoalStatusCommand{}))
	if status["status"] != "paused" || status["turns"] != float64(0) {
		t.Fatal("a failed turn is retried or counted", status)
	}
}

func TestServerCancelNamesReason(t *testing.T) {
	input, output := startedServer(t, `[{"reply":{"text":"late"},"delay_ms":5000}]`)
	turn := result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "hi"}))
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "2", Command: protocol.CancelCommand{}})
	if got := nextEvent(t, output, "error")["message"]; got != "agent stopped: cancelled: User Cancelled" {
		t.Fatal(got, turn)
	}
}

func TestServerPromptAttachments(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"seen"}}]`)
	workspace := server.app.Config().Workspace
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	missing := call(t, input, output, "1", protocol.PromptCommand{Text: "hi", Attachments: []string{"missing.png"}})
	if missing["error"] == nil {
		t.Fatal("a missing attachment started a turn", missing)
	}
	image := "\x89PNG\r\n\x1a\n" + strings.Repeat("\x00", 16)
	if err := os.WriteFile(filepath.Join(workspace, "shot.png"), []byte(image), 0o600); err != nil {
		t.Fatal(err)
	}
	result(t, call(t, input, output, "2", protocol.PromptCommand{Text: "hi", Attachments: []string{"shot.png"}}))
	nextEvent(t, output, "turn_finished")
	records, err := harness.ReadLiveRecords(workspace+"/state", server.app.SessionID())
	if err != nil || !strings.Contains(joined(records), `shot.png`) {
		t.Fatal(joined(records), err)
	}
}

func TestServerTurnPanicKeepsTheSession(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[{"panic":"provider call exploded","reply":{}},{"reply":{"text":"still here"}}]`)
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	for _, id := range []string{"1", "2"} {
		result(t, call(t, input, output, id, protocol.PromptCommand{Text: "go " + id}))
		finished := nextEvent(t, output, "turn_finished")
		if want := map[string]string{"1": "failed", "2": "completed"}[id]; finished["status"] != want {
			t.Fatal(id, finished)
		}
	}
}

func TestServerSideQuestionPanicIsReported(t *testing.T) {
	_, input, output := sideServer(t, `[{"panic":"boom","reply":{}}]`)
	result(t, call(t, input, output, "1", protocol.BtwCommand{Text: "why"}))
	if finished := nextEvent(t, output, "turn_finished"); finished["status"] != "failed" {
		t.Fatal(finished)
	}
}
