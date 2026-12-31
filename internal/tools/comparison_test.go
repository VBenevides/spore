package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

type comparisonReadsEnv struct {
	sandbox.Environment
	reads int
}

func (e *comparisonReadsEnv) Execute(ctx context.Context, op sandbox.Operation) (sandbox.Output, error) {
	if op.Kind == sandbox.OpRead || op.Kind == sandbox.OpReadRawSlice {
		e.reads++
	}
	return e.Environment.Execute(ctx, op)
}

func TestOfflineEditRecoveryComparison(t *testing.T) {
	legacy := agent.SourceSlim
	for _, c := range []struct {
		name          string
		composition   agent.Composition
		recoveryReads int
	}{
		{"regular_default", agent.Composition{}, 0},
		{"slim_default", agent.Composition{Preset: legacy}, 0},
		{"slim_explicit_legacy", agent.Composition{Preset: legacy, ToolOutput: &legacy}, 1},
		{"regular_slim_schemas", agent.Composition{ToolSchemas: &legacy}, 0},
	} {
		t.Run(c.name, func(t *testing.T) {
			root := t.TempDir()
			writeFile(t, root, "file", "one\ntwo\n")
			env := &comparisonReadsEnv{Environment: testEnvironment(t, root)}
			toolset := slimTools(t, c.composition, root)
			action := func(id, name, args string) models.Step {
				return models.Step{Reply: models.Reply{StopReason: "tool_calls", ToolCalls: []models.ToolCall{{ID: id, Name: name, Arguments: []byte(args)}}}}
			}
			steps := []models.Step{action("read", "read", `{"path":"file"}`), action("first", "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)}
			if c.recoveryReads != 0 {
				steps = append(steps, action("recovery", "read", `{"path":"file"}`))
			}
			steps = append(steps, action("second", "edit", `{"path":"file","edits":[{"oldText":"ONE","newText":"again"}]}`), models.Step{Reply: models.Reply{Text: "done", StopReason: "stop"}})
			provider := models.NewScripted(steps)
			runner, err := agent.New(provider, toolset, env, policy.NewToolPolicy(policy.ModeExec, "read", "edit", "write", "bash", "search", "ast_search"))
			if err != nil {
				t.Fatal(err)
			}
			runner.SetComposition(c.composition)
			store := &comparisonStore{}
			start := time.Now()
			_, err = runner.Run(t.Context(), &agent.Turn{System: "fixture", Prompt: "Apply two edits and verify the displayed result.", Store: store}, make(chan agent.Event, 256))
			if err != nil {
				t.Fatal(err)
			}
			requests := provider.Requests()
			bytes, err := json.Marshal(requests)
			if err != nil {
				t.Fatal(err)
			}
			if readFile(t, root, "file") != "again\ntwo\n" || env.reads != 1+c.recoveryReads || len(requests) != 4+c.recoveryReads {
				t.Fatal("comparison behavior changed", env.reads, len(requests))
			}
			for _, request := range requests {
				for _, message := range request.Messages {
					if message.Role == "tool" && message.IsError {
						t.Fatal("unexpected repair", message.Text)
					}
				}
			}
			outputBytes := 0
			for _, message := range requests[len(requests)-1].Messages {
				if message.Role == "tool" {
					outputBytes += len(message.Text)
				}
			}
			t.Logf("comparison_metrics case=%s request_bytes=%d tool_output_bytes=%d model_calls=%d repair_calls=0 recovery_reads=%d elapsed_us=%d cost=null", c.name, len(bytes), outputBytes, len(requests), c.recoveryReads, time.Since(start).Microseconds())
		})
	}
}

// The agent Store interface needs only these records for this bounded fixture.
type comparisonStore struct{ records []jsontext.Value }

func (s *comparisonStore) Records() []jsontext.Value { return s.records }
func (s *comparisonStore) RecordCount() int          { return len(s.records) }
func (s *comparisonStore) Append(record jsontext.Value) error {
	s.records = append(s.records, record.Clone())
	return nil
}
