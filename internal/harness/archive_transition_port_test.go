package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

type transitionPortStore struct {
	records []jsontext.Value
	fail    bool
}

func (s *transitionPortStore) Records() []jsontext.Value { return s.records }
func (s *transitionPortStore) RecordCount() int          { return len(s.records) }
func (s *transitionPortStore) Append(entry jsontext.Value) error {
	if s.fail && recordKind(entry) == "context_checkpoint" {
		return errors.New("injected checkpoint failure")
	}
	s.records = append(s.records, entry.Clone())
	return nil
}
func transitionPortFixture(t *testing.T, fail bool) *transitionPortStore {
	t.Helper()
	call := "old-call"
	request := models.AssistantText("OLD_ASSISTANT")
	request.ToolCalls = []models.ToolCall{{ID: call, Name: "read", Arguments: jsontext.Value(`{"path":"old"}`)}}
	return &transitionPortStore{fail: fail, records: []jsontext.Value{jsontext.Value(`{"type":"session","page_context_version":1}`), jsontext.Value(said("user", "OLD_USER required constraint: safe paths")), messageEntry("message", request), messageEntry("tool_outcome", models.ToolMessage(call, "OLD_TOOL", false))}}
}
func transitionPortRun(t *testing.T, provider models.Provider, manager *ContextManager, store *transitionPortStore, prompt string) ([]models.Message, []agent.Event, error) {
	t.Helper()
	engine, err := agent.New(provider, nil, &sandbox.FakeEnvironment{}, policy.NewToolPolicy(policy.ModePlan))
	must(t, err)
	engine.SetContext(manager)
	history, err := Restore(store.records)
	must(t, err)
	turn := agent.Turn{System: "trusted constraints", Prompt: prompt, History: history, Store: store}
	events := make(chan agent.Event, 64)
	_, err = engine.Run(context.Background(), &turn, events)
	close(events)
	var collected []agent.Event
	for event := range events {
		collected = append(collected, event)
	}
	return turn.History, collected, err
}
func transitionPortCommitted(events []agent.Event) bool {
	for _, event := range events {
		if _, ok := event.(agent.ContextCommittedEvent); ok {
			return true
		}
	}
	return false
}

// The second Stream call is generation, after the first call makes the summary.
type checkpointObservedProvider struct {
	*models.Scripted
	store *transitionPortStore
	t     *testing.T
	calls int
}

func (p *checkpointObservedProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	if p.calls == 1 {
		committed := false
		for _, record := range p.store.records {
			if recordKind(record) == "context_checkpoint" {
				committed = true
			}
		}
		if !committed {
			p.t.Error("generation started before the checkpoint append")
		}
	}
	p.calls++
	return p.Scripted.Stream(ctx, request, events)
}

func TestArchiveTransitionCommitsBeforeGenerationAndDoesNotRepeatOnResume(t *testing.T) {
	store := transitionPortFixture(t, false)
	original := append([]jsontext.Value(nil), store.records...)
	script := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "Required constraint: safe paths; prior work complete."}}, {Reply: models.Reply{Text: "new answer"}}, {Reply: models.Reply{Text: "future answer"}}})
	provider := &checkpointObservedProvider{Scripted: script, store: store, t: t}
	manager := NewContextManager(provider)
	manager.CompactNext()
	history, events, err := transitionPortRun(t, provider, manager, store, "current")
	must(t, err)
	if !reflect.DeepEqual(store.records[:len(original)], original) {
		t.Fatal("transition changed original records")
	}
	pages := IndexPages(store.records)
	if len(pages) == 0 || pages[0].Archived == nil || !*pages[0].Archived {
		t.Fatal("prior page not archived")
	}
	if !transitionPortCommitted(events) {
		t.Fatal("missing committed event")
	}
	restored, err := Restore(store.records)
	must(t, err)
	// The journal decoder materializes null provider data and empty tool-call
	// slices. Compare wire values, not Go's nil container representation.
	if !jsonEqual(mustJSON(history), mustJSON(restored)) {
		t.Fatal("restore differs from in-memory history")
	}
	requests := script.Requests()
	if len(requests) != 2 {
		t.Fatal("expected summary and generation", len(requests))
	}
	generated := string(mustJSON(requests[1]))
	for _, required := range []string{"OLD_USER", "safe paths", "trusted constraints"} {
		if !strings.Contains(generated, required) {
			t.Fatal("generation lost constraint", required)
		}
	}
	for _, old := range []string{"OLD_ASSISTANT", "OLD_TOOL"} {
		if strings.Contains(generated, old) {
			t.Fatal("generation contains archived body", old)
		}
	}
	_, events, err = transitionPortRun(t, provider, NewContextManager(provider), store, "future")
	must(t, err)
	checkpoints := 0
	for _, record := range store.records {
		if recordKind(record) == "context_checkpoint" {
			checkpoints++
		}
	}
	if checkpoints != 1 || transitionPortCommitted(events) {
		t.Fatal("resume repeated checkpoint", checkpoints)
	}
	requests = script.Requests()
	if len(requests) != 3 {
		t.Fatal("resume ran another summary", len(requests))
	}
	future := string(mustJSON(requests[2]))
	if !strings.Contains(future, "OLD_USER") || strings.Contains(future, "OLD_ASSISTANT") || strings.Contains(future, "OLD_TOOL") {
		t.Fatal("resume lost archive boundary")
	}
}

func TestFailedSummaryOrCheckpointNeverConfirmsArchiveOrRunsGeneration(t *testing.T) {
	for _, fail := range []bool{false, true} {
		name := "summary"
		if fail {
			name = "checkpoint"
		}
		t.Run(name, func(t *testing.T) {
			step := models.Step{Reply: models.Reply{Text: "required constraints retained"}}
			if !fail {
				message := "summary unavailable"
				step.Error = &message
			}
			provider := models.NewScripted([]models.Step{step})
			manager := NewContextManager(provider)
			manager.CompactNext()
			store := transitionPortFixture(t, fail)
			history, events, err := transitionPortRun(t, provider, manager, store, "current")
			if err == nil {
				t.Fatal("failed transition reported success")
			}
			pages := IndexPages(store.records)
			if len(pages) == 0 || pages[0].Archived == nil || *pages[0].Archived {
				t.Fatal("failed transition archived page")
			}
			if len(provider.Requests()) != 1 || transitionPortCommitted(events) {
				t.Fatal("failed transition generated or confirmed archive")
			}
			found := false
			for _, message := range history {
				if strings.Contains(message.Text, "OLD_USER") {
					found = true
				}
			}
			if !found {
				t.Fatal("failed transition lost original user constraint")
			}
		})
	}
}
