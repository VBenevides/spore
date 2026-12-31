package server

import (
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestServerSessionControls(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[]`)
	next := 0
	ask := func(command protocol.Command) map[string]any {
		next++
		id := string(rune('a' + next))
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
		for {
			frame := readTestFrame(t, output)
			if frame["id"] != id {
				continue
			}
			if frame["error"] != nil {
				return map[string]any{"error": frame["error"]}
			}
			result, _ := frame["result"].(map[string]any)
			return result
		}
	}
	ask(protocol.InitializeCommand{Version: 1})
	if reply := ask(protocol.SetDelegationCommand{}); reply["enabled"] != true {
		t.Fatalf("toggle: %v", reply)
	}
	off := false
	if reply := ask(protocol.SetDelegationCommand{Enabled: &off}); reply["enabled"] != false {
		t.Fatalf("disable: %v", reply)
	}
	route := "codex/gpt-6.1-sol"
	if reply := ask(protocol.SetFallbackCommand{Route: &route}); reply["error"] != nil {
		t.Fatalf("fallback: %v", reply)
	}
	if reply := ask(protocol.SetSandboxCommand{}); reply["backend"] != "none" || reply["applied"] != false {
		t.Fatalf("sandbox status: %v", reply)
	}
	if reply := ask(protocol.StatsCommand{}); reply["peak_rss_bytes"] == nil || reply["session"] == nil && reply["records"] == nil {
		t.Fatalf("stats: %v", reply)
	}
	if reply := ask(protocol.ApprovalProfileCommand{}); reply["path"] == nil || reply["entries"] == nil {
		t.Fatalf("profile: %v", reply)
	}
	if reply := ask(protocol.CleanStorageCommand{}); reply["sessions_deleted"] != 0.0 {
		t.Fatalf("storage: %v", reply)
	}
}

func TestServerGoalTaskAndListCommands(t *testing.T) {
	input, output := startedServer(t, `[]`)
	next := 0
	ask := func(command protocol.Command) map[string]any {
		t.Helper()
		next++
		return call(t, input, output, "c"+itoa(uint64(next)), command)
	}
	ok := func(command protocol.Command) map[string]any {
		t.Helper()
		return result(t, ask(command))
	}
	// The empty script fails each goal turn, which pauses the goal again.
	paused := func() {
		t.Helper()
		for nextEvent(t, output, "notice")["message"] != "Goal paused after a failed turn; /goal resume continues it." {
		}
	}
	ok(protocol.GoalSetCommand{Objective: "ship it"})
	paused()
	ok(protocol.GoalSaveCommand{Name: "ship-it"})
	ok(protocol.GoalUpdateCommand{Name: "ship-it", Objective: "ship it twice"})
	if listed, _ := protocol.Encode(ok(protocol.GoalListCommand{})); !strings.Contains(string(listed), "ship it twice") {
		t.Fatalf("templates: %s", listed)
	}
	if got := ok(protocol.GoalPauseCommand{}); got["status"] != "paused" {
		t.Fatal("pause", got)
	}
	if got := ok(protocol.GoalSelectCommand{Name: "ship-it"}); got["objective"] != "ship it twice" {
		t.Fatal("select", got)
	}
	ok(protocol.GoalResumeCommand{})
	paused()
	ok(protocol.GoalClearCommand{})
	if got := ask(protocol.GoalSaveCommand{Name: "none"}); got["error"] == nil {
		t.Fatal("saved a cleared goal", got)
	}

	if got := ok(protocol.SetYoloCommand{}); got["yolo"] != true {
		t.Fatal("yolo toggle", got)
	}
	off := false
	if got := ok(protocol.SetYoloCommand{On: &off}); got["yolo"] != false {
		t.Fatal("yolo off", got)
	}
	if got := ok(protocol.ListAccountsCommand{}); len(got) == 0 {
		t.Fatal("accounts", got)
	}
	ok(protocol.ListJobsCommand{})
	if got := ok(protocol.ListAgentsCommand{}); got["agents"] == nil {
		t.Fatal("agents", got)
	}
	session := ok(protocol.NewSessionCommand{})["session"].(string)
	if got := ask(protocol.AgentDetailCommand{Session: session, Agent: "missing"}); got["error"] == nil {
		t.Fatal("found a missing agent", got)
	}
	if got := ask(protocol.ReadTasksCommand{Session: session}); got["error"] == nil {
		t.Fatal("read tasks without the todo tool", got)
	}
}

func TestServerTaskCommands(t *testing.T) {
	config := harness.DefaultConfig()
	root := t.TempDir()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	config.Tools = append(config.Tools, "todo")
	server, input, output, _ := serveTestApplication(t, config)
	session := server.app.SessionID()
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	board := result(t, call(t, input, output, "1", protocol.ReadTasksCommand{Session: session}))
	if board["revision"] != 0.0 {
		t.Fatal("new board", board)
	}
	update := protocol.UpdateTasksCommand{TaskUpdate: protocol.TaskUpdate{Session: session, Change: protocol.TaskChange{
		Op: "init", Phases: []protocol.PlannedPhase{{Name: "Port", Tasks: []string{"write tests"}}}}}}
	if got := result(t, call(t, input, output, "2", update)); got["revision"] != 1.0 {
		t.Fatal("update", got)
	}
	// A repeated update is safe. A different one at the old revision is stale.
	if got := result(t, call(t, input, output, "repeat", update)); got["revision"] != 1.0 {
		t.Fatal("repeat", got)
	}
	stale := update
	stale.Change.Phases = []protocol.PlannedPhase{{Name: "Other", Tasks: []string{"other"}}}
	if got := call(t, input, output, "3", stale); got["error"] == nil {
		t.Fatal("accepted a stale revision", got)
	}
	got, _ := protocol.Encode(result(t, call(t, input, output, "4", protocol.ReadTasksCommand{Session: session})))
	if !strings.Contains(string(got), "write tests") {
		t.Fatalf("board: %s", got)
	}
}
