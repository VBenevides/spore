package server

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness/secrets"
	"github.com/VBenevides/spore/internal/protocol"
)

// A workspace secret that reaches a reply must not leave the server.
func TestServerMasksWorkspaceSecrets(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	const secret = "fixture-private-value-0123456789"
	dotenv := filepath.Join(server.app.Config().Workspace, ".env")
	if err := os.WriteFile(dotenv, []byte("API_KEY="+secret+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	ask := func(id string, command protocol.Command) string {
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
		for {
			frame := readTestFrame(t, output)
			text := fmt.Sprint(frame)
			if strings.Contains(text, secret) {
				t.Fatalf("secret left the server: %s", text)
			}
			if frame["id"] == id {
				if frame["error"] != nil {
					t.Fatalf("%s: %v", id, frame["error"])
				}
				return text
			}
		}
	}
	ask("1", protocol.InitializeCommand{Version: 1})
	ask("2", protocol.GoalSetCommand{Objective: "rotate " + secret})
	if reply := ask("3", protocol.GoalStatusCommand{}); !strings.Contains(reply, "rotate ") {
		t.Fatalf("the goal is missing: %s", reply)
	}
}

func TestCompletionBatchRedaction(t *testing.T) {
	root := t.TempDir()
	const known = "fixture-known-secret-0123456789"
	const fresh = "fixture-fresh-secret-9876543210"
	path := filepath.Join(root, ".env")
	if err := os.WriteFile(path, []byte("API_KEY="+known+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	filter := secrets.NewFilter(root, t.TempDir())
	mask := redactor{filter: filter}
	display := func(kind protocol.EventKind) string {
		t.Helper()
		data, err := protocol.Notification(protocol.Event{Sequence: 1, Kind: kind})
		if err != nil {
			t.Fatal(err)
		}
		shown, err := mask.display(outFrame{data: data})
		if err != nil {
			t.Fatal(err)
		}
		return string(shown)
	}
	display(protocol.JobsStateEvent{SessionID: "session", Jobs: []protocol.JobSummary{}})
	if err := os.WriteFile(path, []byte("API_KEY="+known+"\nOTHER_TOKEN="+fresh+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	// Saved summaries carry only a count and fixed text. They still mask known
	// values without initiating another workspace discovery walk.
	if shown := display(protocol.NoticeEvent{Message: "Saved job outcomes: 32. " + known}); strings.Contains(shown, known) {
		t.Fatal("known secret leaked from a notice")
	}
	cached, err := filter.Cached().Display([]byte(`"` + fresh + `"`))
	if err != nil || !strings.Contains(string(cached), fresh) {
		t.Fatal("metadata notice refreshed discovery", err)
	}
	// New output must still discover and mask newly introduced secret values.
	if shown := display(protocol.JobStorageErrorEvent{SessionID: "session", Message: known}); strings.Contains(shown, known) {
		t.Fatal("known secret leaked from storage error")
	}
	if shown := display(protocol.NoticeEvent{Message: "Saved job outcomes: 32 finished jobs. See /jobs for details."}); strings.Contains(shown, known) {
		t.Fatal("known secret leaked from summary")
	}
	if shown := display(protocol.TurnFinishedEvent{}); strings.Contains(shown, fresh) {
		t.Fatal("new output leaked a secret")
	}
	cached, err = filter.Cached().Display([]byte(`"` + fresh + `"`))
	if err != nil || strings.Contains(string(cached), fresh) {
		t.Fatal("new output did not refresh secret discovery", err)
	}
}
