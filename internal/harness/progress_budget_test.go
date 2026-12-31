package harness

import (
	"encoding/json/v2"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
	"github.com/VBenevides/spore/internal/tools"
)

func TestHeadlessCommandOutputEventBudget(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, c := range []struct {
			name, stdout string
			code         int
		}{
			{"empty", "", 0}, {"short", "done\n", 0}, {"redraw", strings.Repeat("\rprogress", 10000) + "\nDONE\n", 0},
			{"failure", "partial\nfailed\n", 2}, {"timeout", "partial\ndeadline exceeded\n", 124}, {"cancel", "partial\ncanceled\n", 130},
		} {
			t.Run(string(source)+"/"+c.name, func(t *testing.T) {
				core, err := tools.Compose(agent.Composition{Preset: source}, agent.PiAssets("/workspace", []string{"bash"}))
				must(t, err)
				output := sandbox.Output{Stdout: c.stdout, ExitCode: c.code}
				capture := t.TempDir()
				env := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{output}, CaptureHost: capture, CaptureInside: capture}
				provider := models.NewScripted([]models.Step{{Reply: models.Reply{ToolCalls: []models.ToolCall{{ID: "cmd", Name: "bash", Arguments: []byte(`{"command":"printf fixture"}`)}}, StopReason: "tool_calls"}}, {Reply: models.Reply{Text: "done", StopReason: "stop"}}})
				runner, err := agent.New(provider, core, env, policy.NewToolPolicy(policy.ModeExec, "bash"))
				must(t, err)
				runner.SetComposition(agent.Composition{Preset: source})
				_, store, err := CreateNamedSession(t.TempDir())
				must(t, err)
				defer testutil.Close(t, store)
				events := make(chan agent.Event, 256)
				_, err = runner.Run(t.Context(), &agent.Turn{System: "fixture", Prompt: "run command", Store: store}, events)
				must(t, err)
				close(events)
				starts, finishes, outputBytes := 0, 0, 0
				var terminal protocol.ToolFinishedEvent
				for event := range events {
					switch e := event.(type) {
					case protocol.ToolStartedEvent:
						starts++
					case protocol.ToolFinishedEvent:
						finishes++
						terminal = e
						outputBytes += len(e.Output)
					}
				}
				if starts != 1 || finishes != 1 || terminal.IsError != (c.code != 0) || outputBytes > 65536 {
					t.Fatal(starts, finishes, terminal.IsError, outputBytes)
				}
				records := 0
				for _, raw := range store.Records() {
					var record struct {
						Type    string         `json:"type"`
						Message models.Message `json:"message"`
					}
					must(t, json.Unmarshal(raw, &record))
					if record.Type == "tool_outcome" {
						records++
						if record.Message.Text != terminal.Output || record.Message.IsError != terminal.IsError {
							t.Fatal("terminal evidence differs from durable record")
						}
					}
				}
				if records != 1 {
					t.Fatal("terminal outcome was not stored", records)
				}
				captures := 0
				must(t, filepath.WalkDir(capture, func(path string, entry fs.DirEntry, err error) error {
					if err != nil {
						return err
					}
					if entry.Name() != "raw.json" {
						return nil
					}
					captures++
					raw, err := os.ReadFile(path)
					if err != nil {
						return err
					}
					var saved sandbox.Output
					if err := json.Unmarshal(raw, &saved); err != nil {
						return err
					}
					if saved != output {
						t.Fatal("raw evidence changed")
					}
					return nil
				}))
				if captures != 1 {
					t.Fatal("missing raw capture", captures)
				}
				t.Logf("progress_metrics source=%s case=%s input_bytes=%d output_events=%d terminal_bytes=%d", source, c.name, len(c.stdout), finishes, outputBytes)
			})
		}
	}
}

func TestSlowProgressSubscriberKeepsLatestBoundedState(t *testing.T) {
	// Job-store notifications use this one-slot watch. A slow client receives the
	// newest sequence, while durable per-job terminal records remain independent.
	watch := newLatestWatch(uint64(0), func(v uint64) uint64 { return v })
	defer watch.closeAll()
	slow, fast := watch.subscribe(), watch.subscribe()
	defer slow.Close()
	defer fast.Close()
	<-fast.Values
	for sequence := uint64(1); sequence <= 10000; sequence++ {
		watch.publish(sequence)
		if got := <-fast.Values; got != sequence {
			t.Fatal("ordered client lost state", got)
		}
	}
	if len(slow.Values) != 1 || cap(slow.Values) != 1 || <-slow.Values != 10000 {
		t.Fatal("slow client queue grew or lost the latest state")
	}
	t.Log("progress_metrics publishes=10000 slow_pending=1 latest=10000")
}
