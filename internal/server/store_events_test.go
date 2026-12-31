package server

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestTaskEventsFollowTheSavedBoard(t *testing.T) {
	config := harness.DefaultConfig()
	root := t.TempDir()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	config.Tools = append(config.Tools, "todo")
	server, input, output, _ := serveTestApplication(t, config)
	session := server.app.SessionID()
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "new", Command: protocol.UpdateTasksCommand{
		TaskUpdate: protocol.TaskUpdate{Session: session, Change: protocol.TaskChange{
			Op: "init", Phases: []protocol.PlannedPhase{{Name: "Build", Tasks: []string{"Inspect source"}}}}}}})
	replied, published := false, false
	for !replied || !published {
		frame := readTestFrame(t, output)
		replied = replied || frame["id"] == "new"
		params, _ := frame["params"].(map[string]any)
		if params["event"] != "tasks_state" || params["data"].(map[string]any)["board"].(map[string]any)["revision"] != 1.0 {
			continue
		}
		stored, err := os.ReadFile(filepath.Join(config.StateDir, "tasks", session, "board.json"))
		if err != nil || !strings.Contains(string(stored), "Inspect source") {
			t.Fatal("the event came before the save", string(stored), err)
		}
		published = true
	}
	if got := call(t, input, output, "other", protocol.ReadTasksCommand{Session: "other"}); got["error"] == nil {
		t.Fatal(got)
	}
	records, err := harness.ReadLiveRecords(config.StateDir, session)
	if err != nil || strings.Contains(joined(records), "Inspect source") {
		t.Fatal("the board reached the journal", err)
	}
}

func TestJobCompletionIsNotRepeatedAfterReconnect(t *testing.T) {
	config := harness.DefaultConfig()
	root := t.TempDir()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	config.DelegationEnabled, config.Mode = false, policy.ModeExec
	server, input, output, done := serveTestApplication(t, config)
	session := server.app.SessionID()
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == "jobs_state" {
			break
		}
	}
	jobs := server.app.Jobs()
	if _, err := jobs.Start(session, "build", "printf x >> count; printf private-output", 1000, nil); err != nil {
		t.Fatal(err)
	}
	var sequence uint64
	for range 500 {
		job, err := jobs.Status(session, "build")
		if err != nil {
			t.Fatal(err)
		}
		if job.Status == protocol.JobSucceeded {
			sequence = job.Sequence
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if sequence == 0 {
		t.Fatal("the job never ended")
	}
	// Notification acknowledgement is asynchronous: observe the event before
	// disconnecting rather than assuming a jobs-list reply acknowledges it.
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == "job_completed" {
			break
		}
	}
	listed := result(t, call(t, input, output, "jobs", protocol.JobsCommand{Session: session}))
	if listed["jobs"].([]any)[0].(map[string]any)["id"] != "build" {
		t.Fatal(listed)
	}
	// Read the completion of the first connection before it ends.
	result(t, call(t, input, output, "stop", protocol.ShutdownCommand{}))
	_ = input.Close()
	select {
	case err := <-done:
		testutil.Check(t, err)
	case <-time.After(10 * time.Second):
		t.Fatal("the server did not stop")
	}

	var app *harness.Application
	var err error
	for range 200 {
		if app, err = harness.OpenApplication(config, "", &session); err == nil {
			break
		}
		time.Sleep(10 * time.Millisecond) // the stopped server releases the journal
	}
	if err != nil {
		t.Fatal(err)
	}
	_, input, output, _ = serveApplication(t, app)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "init", Command: protocol.InitializeCommand{Version: 1}})
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == "job_completed" {
			t.Fatal("the completion was repeated", params)
		}
		if params["event"] == "jobs_state" {
			row := params["data"].(map[string]any)["jobs"].([]any)[0].(map[string]any)
			if row["sequence"] != float64(sequence) {
				t.Fatal(row["sequence"], sequence)
			}
			break
		}
	}
	if data, err := os.ReadFile(filepath.Join(root, "count")); err != nil || string(data) != "x" {
		t.Fatal(string(data), err)
	}
	if got := call(t, input, output, "stale", protocol.JobsCommand{Session: "other"}); got["error"] == nil {
		t.Fatal(got)
	}
}
