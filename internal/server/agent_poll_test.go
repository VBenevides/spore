package server

import (
	"fmt"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestExternalAgentRecordsArrive(t *testing.T) {
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	config.DelegationEnabled = true
	server, input, output, _ := serveTestApplication(t, config)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	directory := filepath.Join(config.StateDir, "delegation", server.app.SessionID())
	if err := os.MkdirAll(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	record := func(id, status string) {
		t.Helper()
		finished := 0
		if status == "completed" {
			finished = 120
		}
		path := filepath.Join(directory, id+".json")
		body := fmt.Sprintf(`{"id":%q,"task":"task","started":100,"finished":%d,"status":%q,"output":"out",`+
			`"output_truncated":false,"error":null,"workspace":null,"evidence":%q}`, id, finished, status, path)
		if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	// wait reads state events until the named agent has the status.
	wait := func(id, status string) {
		t.Helper()
		started := time.Now()
		for {
			snapshot, _ := nextEvent(t, output, "state")["snapshot"].(map[string]any)
			delegation, _ := snapshot["delegation"].(map[string]any)
			agents, _ := delegation["agents"].([]any)
			for _, value := range agents {
				if agent := value.(map[string]any); agent["id"] == id && agent["status"] == status {
					if time.Since(started) > 3*time.Second {
						t.Fatal("slow update", time.Since(started))
					}
					return
				}
			}
		}
	}
	record("agent-external", "running")
	wait("agent-external", "running")
	// Another process completes the durable record.
	record("agent-external", "completed")
	wait("agent-external", "completed")

	if err := os.WriteFile(filepath.Join(directory, "agent-partial.json"), []byte(`{"id":"agent-partial"`), 0o600); err != nil {
		t.Fatal(err)
	}
	time.Sleep(1200 * time.Millisecond)
	state := result(t, call(t, input, output, "partial", protocol.StateCommand{}))
	for _, value := range state["delegation"].(map[string]any)["agents"].([]any) {
		if value.(map[string]any)["id"] == "agent-partial" {
			t.Fatal(state["delegation"])
		}
	}
	record("agent-partial", "completed")
	wait("agent-partial", "completed")
}
