package server

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// compactionServer runs two long interactions, then answers the summary request
// after delay milliseconds.
func compactionServer(t *testing.T, delay int) (*Server, io.WriteCloser, *bufio.Reader) {
	t.Helper()
	root := t.TempDir()
	reply := func(text string, delay int) map[string]any {
		return map[string]any{"delay_ms": delay, "reply": map[string]any{
			"text": text, "tool_calls": []any{}, "stop_reason": "stop",
			"usage": map[string]any{"input_tokens": 7, "output_tokens": 3},
		}}
	}
	long := strings.Repeat("word ", 400)
	data, err := json.Marshal([]any{reply(long, 0), reply(long, 0), reply("SUMMARY", delay), reply("SUMMARY", 0)})
	if err != nil {
		t.Fatal(err)
	}
	script := filepath.Join(root, "script.json")
	if err := os.WriteFile(script, data, 0o600); err != nil {
		t.Fatal(err)
	}
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend, config.Script = root, filepath.Join(root, "state"), "none", &script
	config.CompactKeepRecent = 50
	server, input, output, _ := serveTestApplication(t, config)
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	for _, id := range []string{"p1", "p2"} {
		call(t, input, output, id, protocol.PromptCommand{Text: id + " " + long})
		for finished := false; !finished; {
			frame := readTestFrame(t, output)
			params, _ := frame["params"].(map[string]any)
			finished = params != nil && params["event"] == "turn_finished"
		}
	}
	return server, input, output
}

// untilReply returns the reply to id and the names of the events before it.
func untilReply(t *testing.T, output *bufio.Reader, id string) (map[string]any, string) {
	t.Helper()
	var events []string
	for {
		frame := readTestFrame(t, output)
		if frame["id"] == id {
			return frame, strings.Join(events, " ")
		}
		if params, ok := frame["params"].(map[string]any); ok {
			name, _ := params["event"].(string)
			events = append(events, name)
		}
	}
}

func TestServerCompact(t *testing.T) {
	_, input, output := compactionServer(t, 0)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	frame, events := untilReply(t, output, "c")
	if result(t, frame)["compacted"] != true {
		t.Fatal(frame, events)
	}
	for _, name := range []string{"context_compaction", "compaction_report", "notice", "state"} {
		if !strings.Contains(events, name) {
			t.Fatalf("missing %s in %q", name, events)
		}
	}
}

func TestServerCompactQueuesChanges(t *testing.T) {
	_, input, output := compactionServer(t, 500)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	if got := call(t, input, output, "1", protocol.NewSessionCommand{}); got["error"] == nil {
		t.Fatal(got)
	}
	if got := call(t, input, output, "2", protocol.CompactCommand{}); got["error"] == nil {
		t.Fatal(got)
	}
	if got := result(t, call(t, input, output, "3", protocol.SetModeCommand{Mode: "plan"})); got["queued"] != true {
		t.Fatal(got)
	}
	if got := result(t, call(t, input, output, "4", protocol.StateCommand{})); got["compacting"] != true || got["mode"] == "plan" {
		t.Fatal(got)
	}
	if frame, events := untilReply(t, output, "c"); result(t, frame)["compacted"] != true {
		t.Fatal(frame, events)
	}
	if got := result(t, call(t, input, output, "5", protocol.StateCommand{})); got["compacting"] != false || got["mode"] != "plan" {
		t.Fatal(got)
	}
}

func TestServerCompactCancel(t *testing.T) {
	_, input, output := compactionServer(t, 60_000)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	if got := result(t, call(t, input, output, "1", protocol.CancelCommand{})); got["requested"] != true {
		t.Fatal(got)
	}
	if frame, _ := untilReply(t, output, "c"); frame["error"] == nil {
		t.Fatal(frame)
	}
}

func TestWritesWaitForTheCompactionCommit(t *testing.T) {
	_, input, output := compactionServer(t, 700)
	before := result(t, call(t, input, output, "initial", protocol.StateCommand{}))
	session, _ := before["session"].(string)
	page := uint64(before["page"].(map[string]any)["prompt_id"].(float64))
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	strict := "strict"
	for id, command := range map[string]protocol.Command{
		"stale": protocol.SetFavoriteCommand{FavoriteUpdate: protocol.FavoriteUpdate{Session: "other", PromptID: page, Favorite: true}},
	} {
		if got := call(t, input, output, id, command); got["error"] == nil {
			t.Fatal(id, got)
		}
	}
	for i, command := range []protocol.Command{
		protocol.SetFavoriteCommand{FavoriteUpdate: protocol.FavoriteUpdate{Session: session, PromptID: page, Favorite: true}},
		protocol.SetApprovalPolicyCommand{Mode: &strict},
		protocol.GoalSetCommand{Objective: "queued goal"},
		protocol.GoalPauseCommand{},
	} {
		if got := result(t, call(t, input, output, fmt.Sprint("write", i), command)); got["queued"] != true || got["deferred"] != true {
			t.Fatal(command.Method(), got)
		}
	}
	during := result(t, call(t, input, output, "during", protocol.StateCommand{}))
	if during["approval_policy"] != before["approval_policy"] || during["page"].(map[string]any)["favorite"] != false {
		t.Fatal(during["approval_policy"], during["page"])
	}
	if goal := call(t, input, output, "goal", protocol.GoalStatusCommand{}); goal["result"] != nil {
		t.Fatal("the goal was written during compaction", goal)
	}
	if frame, events := untilReply(t, output, "c"); result(t, frame)["compacted"] != true {
		t.Fatal(frame, events)
	}
	after := result(t, call(t, input, output, "after", protocol.StateCommand{}))
	if after["approval_policy"] != "strict" || after["compacting"] != false || after["active_turn"] != nil ||
		after["page"].(map[string]any)["favorite"] != true {
		t.Fatal(after["approval_policy"], after["compacting"], after["active_turn"], after["page"])
	}
	goal := result(t, call(t, input, output, "goal-after", protocol.GoalStatusCommand{}))
	if goal["objective"] != "queued goal" || goal["status"] != "paused" {
		t.Fatal(goal)
	}
}

func TestPromptDuringCompactionIsKept(t *testing.T) {
	server, input, output := compactionServer(t, 700)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "three", Command: protocol.PromptCommand{Text: "third"}})
	finished := false
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
			finished = true
		}
		if frame["id"] == "c" {
			if result(t, frame)["compacted"] != true || !finished {
				t.Fatal("compaction must commit after the turn", frame, finished)
			}
			break
		}
	}
	session := server.app.SessionID()
	records, _, err := harness.ReadLiveLite(server.app.Config().StateDir, session)
	if err != nil {
		t.Fatal(err)
	}
	all := ""
	for _, record := range records {
		all += string(record)
	}
	if !strings.Contains(all, `"third"`) || strings.Count(all, `"context_checkpoint"`) != 1 {
		t.Fatal(all)
	}
}

func TestIdleFavoriteShowsInTheState(t *testing.T) {
	_, input, output := compactionServer(t, 0)
	before := result(t, call(t, input, output, "before", protocol.StateCommand{}))
	session, _ := before["session"].(string)
	page := uint64(before["page"].(map[string]any)["prompt_id"].(float64))
	result(t, call(t, input, output, "favorite", protocol.SetFavoriteCommand{
		FavoriteUpdate: protocol.FavoriteUpdate{Session: session, PromptID: page, Favorite: true}}))
	after := result(t, call(t, input, output, "after", protocol.StateCommand{}))
	if after["page"].(map[string]any)["favorite"] != true {
		t.Fatal(after["page"])
	}
}

func TestSessionChangesWaitForCompaction(t *testing.T) {
	_, input, output := compactionServer(t, 60_000)
	before := result(t, call(t, input, output, "before", protocol.StateCommand{}))
	session, _ := before["session"].(string)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	for id, command := range map[string]protocol.Command{
		"new":    protocol.NewSessionCommand{},
		"resume": protocol.ResumeCommand{Session: session},
		"branch": protocol.BranchSessionCommand{Session: session, Page: 1},
		"rewind": protocol.RewindSessionCommand{Session: session, Page: 1},
		"delete": protocol.DeleteSessionCommand{Session: session},
	} {
		if got := call(t, input, output, id, command); !strings.Contains(errorText(got), "compaction is in progress") {
			t.Fatal(id, got)
		}
	}
	for id, command := range map[string]protocol.Command{
		"sessions": protocol.ListSessionsCommand{},
		"tree":     protocol.SessionTreeCommand{Session: session},
		"accounts": protocol.ListAccountsCommand{},
		"settings": protocol.GetSettingsCommand{},
	} {
		result(t, call(t, input, output, id, command))
	}
	// A queued write still applies, once, after a cancel.
	strict := "strict"
	result(t, call(t, input, output, "strict", protocol.SetApprovalPolicyCommand{Mode: &strict}))
	result(t, call(t, input, output, "goal", protocol.GoalSetCommand{Objective: "queued goal"}))
	if got := result(t, call(t, input, output, "cancel", protocol.CancelCommand{})); got["requested"] != true {
		t.Fatal(got)
	}
	if frame, _ := untilReply(t, output, "c"); frame["error"] == nil {
		t.Fatal(frame)
	}
	after := result(t, call(t, input, output, "after", protocol.StateCommand{}))
	if after["approval_policy"] != "strict" || after["compacting"] != false || after["session"] != session {
		t.Fatal(after["approval_policy"], after["compacting"], after["session"])
	}
	if goal := result(t, call(t, input, output, "goal-after", protocol.GoalStatusCommand{})); goal["objective"] != "queued goal" {
		t.Fatal(goal)
	}
	result(t, call(t, input, output, "new-after", protocol.NewSessionCommand{}))
}

func TestShutdownDuringCompactionLeavesAValidJournal(t *testing.T) {
	server, input, output := compactionServer(t, 60_000)
	config, session := server.app.Config(), server.app.SessionID()
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "c", Command: protocol.CompactCommand{}})
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "s", Command: protocol.ShutdownCommand{}})
	untilReply(t, output, "s")
	var reopened Application
	var err error
	for range 200 {
		if reopened, err = openTestApplication(config, &session); err == nil {
			break
		}
		time.Sleep(10 * time.Millisecond) // the stopped server releases the journal
	}
	if err != nil {
		t.Fatal(err)
	}
	app := reopened.(*harness.Application)
	defer testutil.Close(t, app)
	if pages := app.Snapshot()["page_count"]; pages != 2 {
		t.Fatal(pages)
	}
}
