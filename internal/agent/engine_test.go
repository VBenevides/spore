package agent

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// testTool is a tool that runs a function. The zero run returns the name.
type testTool struct {
	name                  string
	write, parallel, soon bool
	run                   func(ctx context.Context, arguments string) (string, error)
	calls                 atomic.Int32
}

func (t *testTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: t.name, Description: "Test.", Parameters: jsontext.Value(`{"type":"object"}`)}
}
func (t *testTool) ReadOnly() bool     { return !t.write }
func (t *testTool) ParallelSafe() bool { return t.parallel }
func (t *testTool) EarlyStart() bool   { return t.soon }
func (t *testTool) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	t.calls.Add(1)
	if t.run == nil {
		return t.name, nil
	}
	return t.run(ctx, string(arguments))
}

func call(id, name string) models.ToolCall {
	return models.ToolCall{ID: id, Name: name, Arguments: jsontext.Value(`{}`)}
}

func replies(list ...models.Reply) []models.Step {
	steps := make([]models.Step, len(list))
	for i, reply := range list {
		steps[i] = models.Step{Reply: reply}
	}
	return steps
}

func text(value string) models.Reply { return models.Reply{Text: value, StopReason: "stop"} }

func calls(list ...models.ToolCall) models.Reply {
	return models.Reply{ToolCalls: list, StopReason: "tool_calls"}
}

type harness struct {
	agent    *Agent
	provider *models.Scripted
	store    *memoryStore
	turn     *Turn
	mu       sync.Mutex
	events   []Event
}

func newHarness(t *testing.T, steps []models.Step, tools ...Tool) *harness {
	t.Helper()
	provider := models.NewScripted(steps)
	var names []string
	for _, tool := range tools {
		names = append(names, tool.Definition().Name)
	}
	agent, err := New(provider, tools, &sandbox.FakeEnvironment{}, policy.NewToolPolicy(policy.ModeExec, names...))
	if err != nil {
		t.Fatal(err)
	}
	store := &memoryStore{}
	return &harness{agent: agent, provider: provider, store: store, turn: &Turn{System: "system", Prompt: "work", Store: store}}
}

// run runs one turn and collects its events.
func (h *harness) run(ctx context.Context) (string, error) {
	return h.runWithEventCapacity(ctx, 0)
}

func (h *harness) runWithEventCapacity(ctx context.Context, capacity int) (string, error) {
	events := make(chan Event, capacity)
	done := make(chan struct{})
	go func() {
		defer close(done)
		for event := range events {
			h.mu.Lock()
			h.events = append(h.events, event)
			h.mu.Unlock()
		}
	}()
	answer, err := h.agent.Run(ctx, h.turn, events)
	close(events)
	<-done
	return answer, err
}

// kinds are the journal entry types.
func (h *harness) kinds() []string {
	var out []string
	for _, entry := range h.store.records {
		out = append(out, RecordKind(entry))
	}
	return out
}

func (h *harness) journal() string {
	var out []string
	for _, entry := range h.store.records {
		out = append(out, string(entry))
	}
	return strings.Join(out, "\n")
}

func (h *harness) outputs() []string {
	var out []string
	for _, message := range h.turn.History {
		if message.Role == "tool" {
			out = append(out, message.Text)
		}
	}
	return out
}

func count[T Event](events []Event) (n int) {
	for _, event := range events {
		if _, ok := event.(T); ok {
			n++
		}
	}
	return n
}

func finished(t *testing.T, events []Event) protocol.TurnFinishedEvent {
	t.Helper()
	if count[protocol.TurnFinishedEvent](events) != 1 {
		t.Fatal("not one final event")
	}
	return events[len(events)-1].(protocol.TurnFinishedEvent)
}

func TestToolTurn(t *testing.T) {
	tool := &testTool{name: "read"}
	h := newHarness(t, replies(calls(call("a", "read")), text("done")), tool)
	answer, err := h.run(t.Context())
	if err != nil || answer != "done" || h.provider.AssertFinished() != nil {
		t.Fatal(answer, err)
	}
	// The intent is saved before the outcome.
	journal := h.journal()
	if intent, outcome := strings.Index(journal, "tool_intent"), strings.Index(journal, "tool_outcome"); intent < 0 || outcome < intent {
		t.Error(journal)
	}
	if got := h.outputs(); !slices.Equal(got, []string{"read"}) || tool.calls.Load() != 1 {
		t.Error(got)
	}
	if final := finished(t, h.events); final.Status != "completed" || final.Text != "done" || final.PromptID == nil || final.ElapsedMS == nil {
		t.Errorf("%+v", final)
	}
	if kinds := h.kinds(); kinds[len(kinds)-1] != "interaction_timing" {
		t.Error(kinds)
	}
	if request := h.provider.Requests()[1]; request.Messages[len(request.Messages)-1].Role != "tool" {
		t.Error("the result is not in the next request")
	}
}

// E1: a mutating call is an ordering barrier. Read-only calls around it run
// together, and results keep the order of the reply.
func TestMutationsAreBarriers(t *testing.T) {
	var mu sync.Mutex
	var log []string
	note := func(value string) {
		mu.Lock()
		defer mu.Unlock()
		log = append(log, value)
	}
	var group sync.WaitGroup
	group.Add(2)
	read := &testTool{name: "read", parallel: true, run: func(_ context.Context, arguments string) (string, error) {
		if strings.Contains(arguments, "first") {
			note("first-start")
			group.Done()
			group.Wait() // Both reads of the group run at the same time.
			time.Sleep(20 * time.Millisecond)
			note("first-end")
			return "first", nil
		}
		if strings.Contains(arguments, "second") {
			group.Done()
			group.Wait()
			note("second-end")
			return "second", nil
		}
		note("third")
		return "third", nil
	}}
	write := &testTool{name: "write", write: true, run: func(context.Context, string) (string, error) {
		note("write")
		return "written", nil
	}}
	arguments := func(id, name, value string) models.ToolCall {
		return models.ToolCall{ID: id, Name: name, Arguments: jsontext.Value(`{"v":"` + value + `"}`)}
	}
	h := newHarness(t, replies(calls(arguments("1", "read", "first"), arguments("2", "read", "second"),
		arguments("3", "write", "x"), arguments("4", "read", "third")), text("done")), read, write)
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if want := []string{"first-start", "second-end", "first-end", "write", "third"}; !slices.Equal(log, want) {
		t.Error(log)
	}
	if got := h.outputs(); !slices.Equal(got, []string{"first", "second", "written", "third"}) {
		t.Error(got)
	}
}

// E2: an early start counts only for the same final call.
func TestEarlyStart(t *testing.T) {
	cancelled := make(chan struct{})
	tool := &testTool{name: "read", parallel: true, soon: true}
	h := newHarness(t, nil, tool)
	early := h.agent.startEarly(t.Context(), []models.ToolCall{call("a", "read")})
	if run := early.take(call("a", "read")); run == nil || (<-run.done).output != "read" {
		t.Fatal("no early run")
	}
	tool.run = func(ctx context.Context, _ string) (string, error) {
		<-ctx.Done()
		close(cancelled)
		return "", ctx.Err()
	}
	early = h.agent.startEarly(t.Context(), []models.ToolCall{call("b", "read")})
	changed := call("b", "read")
	changed.Arguments = jsontext.Value(`{"other":1}`)
	if early.take(changed) != nil {
		t.Error("took a changed call")
	}
	<-cancelled
	if len(h.agent.permits) != 0 {
		t.Error("permit not released")
	}
	// A call that cannot start early ends the prefix.
	other := &testTool{name: "write", write: true}
	h = newHarness(t, nil, other, tool)
	early = h.agent.startEarly(t.Context(), []models.ToolCall{call("w", "write"), call("r", "read")})
	if len(early.runs) != 0 {
		t.Error("started after a barrier")
	}
}

func TestEarlyStartRunsOnce(t *testing.T) {
	tool := &testTool{name: "read", parallel: true, soon: true}
	h := newHarness(t, replies(calls(call("a", "read")), text("done")), tool)
	if _, err := h.run(t.Context()); err != nil || tool.calls.Load() != 1 {
		t.Error(err, tool.calls.Load())
	}
}

// E3: a truncated text answer is continued at most two times.
func TestContinuationLimit(t *testing.T) {
	part := func(value string) models.Reply { return models.Reply{Text: value, Truncated: true} }
	h := newHarness(t, replies(part("a "), part("b "), part("c "), text("never")))
	_, err := h.run(t.Context())
	if !errors.Is(err, ErrIncompleteResponse) || len(h.provider.Requests()) != 3 {
		t.Fatal(err, len(h.provider.Requests()))
	}
	if !strings.Contains(h.journal(), `"a b c "`) || strings.Contains(h.journal(), continuationPrompt) {
		t.Error(h.journal())
	}
	h = newHarness(t, replies(part("a "), text("b")))
	if answer, err := h.run(t.Context()); err != nil || answer != "a b" {
		t.Error(answer, err)
	}
}

func TestTruncatedCallsNeverRun(t *testing.T) {
	tool := &testTool{name: "read", parallel: true, soon: true}
	truncated := calls(call("a", "read"))
	truncated.Truncated = true
	h := newHarness(t, replies(truncated, text("done")), tool)
	if _, err := h.run(t.Context()); err != nil || tool.calls.Load() != 0 {
		t.Fatal(err, tool.calls.Load())
	}
	if got := h.outputs(); len(got) != 1 || !strings.Contains(got[0], "was not executed") {
		t.Error(got)
	}
}

// E4: a panic of a tool becomes a failed result, and its siblings finish.
func TestToolPanic(t *testing.T) {
	bad := &testTool{name: "bad", parallel: true, run: func(context.Context, string) (string, error) { panic("boom") }}
	good := &testTool{name: "good", parallel: true}
	h := newHarness(t, replies(calls(call("a", "bad"), call("b", "good")), text("done")), bad, good)
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if got := h.outputs(); !slices.Equal(got, []string{"execution failed: tool task failed", "good"}) {
		t.Error(got)
	}
	if len(h.agent.permits) != 0 {
		t.Error("permit not released")
	}
}

func TestConcurrencyLimitAndCancel(t *testing.T) {
	var running, most atomic.Int32
	ctx, cancel := context.WithCancel(t.Context())
	started := make(chan struct{}, 32)
	tool := &testTool{name: "read", parallel: true, run: func(ctx context.Context, _ string) (string, error) {
		now := running.Add(1)
		for old := most.Load(); now > old && !most.CompareAndSwap(old, now); old = most.Load() {
		}
		started <- struct{}{}
		<-ctx.Done()
		running.Add(-1)
		return "", ctx.Err()
	}}
	var list []models.ToolCall
	for _, id := range strings.Fields("a b c d e f g h i j k l") {
		list = append(list, call(id, "read"))
	}
	h := newHarness(t, replies(calls(list...)), tool)
	go func() {
		for range toolConcurrency {
			<-started
		}
		cancel()
	}()
	if _, err := h.run(ctx); err == nil {
		t.Fatal("no error")
	}
	if most.Load() != toolConcurrency || tool.calls.Load() != toolConcurrency || running.Load() != 0 || len(h.agent.permits) != 0 {
		t.Error(most.Load(), tool.calls.Load(), running.Load(), len(h.agent.permits))
	}
	// No invented outcomes.
	if len(h.outputs()) != 0 || finished(t, h.events).Status != "cancelled" {
		t.Error(h.outputs(), finished(t, h.events))
	}
}

func TestCancelReason(t *testing.T) {
	ctx, cancel := context.WithCancelCause(t.Context())
	cancel(errors.New("user stopped"))
	h := newHarness(t, replies(text("never")))
	_, err := h.run(ctx)
	if err == nil || err.Error() != "agent stopped: cancelled: user stopped" || len(h.provider.Requests()) != 0 {
		t.Error(err)
	}
}

func TestPlanModeAndUnknownTool(t *testing.T) {
	tool := &testTool{name: "write", write: true}
	h := newHarness(t, replies(calls(call("a", "write"))), tool)
	h.agent.SetPolicy(policy.NewToolPolicy(policy.ModePlan, "write"))
	if _, err := h.run(t.Context()); !errors.Is(err, policy.ErrDenied) || tool.calls.Load() != 0 {
		t.Error(err)
	}
	if got := h.outputs(); len(got) != 1 || !strings.HasPrefix(got[0], "tool call not executed: execution denied") {
		t.Error(got)
	}
	h = newHarness(t, replies(calls(call("a", "none"))), tool)
	if _, err := h.run(t.Context()); err == nil || tool.calls.Load() != 0 {
		t.Error(err)
	}
}

func TestDuplicateCallID(t *testing.T) {
	tool := &testTool{name: "write", write: true}
	h := newHarness(t, replies(calls(call("a", "write")), calls(call("a", "write"))), tool)
	if _, err := h.run(t.Context()); err == nil || tool.calls.Load() != 1 {
		t.Error(err, tool.calls.Load())
	}
}

type gate struct {
	err   error
	asked int
}

func (g *gate) Request(context.Context, models.ToolCall, *policy.Ask, chan<- Event) (jsontext.Value, error) {
	g.asked++
	return jsontext.Value(`{"ok":true}`), g.err
}

func TestApprovals(t *testing.T) {
	tool := &testTool{name: "write", write: true}
	h := newHarness(t, replies(calls(call("a", "write")), text("done")), tool)
	approvals := &gate{}
	h.agent.SetApprovals(approvals)
	if _, err := h.run(t.Context()); err != nil || approvals.asked != 1 || tool.calls.Load() != 1 {
		t.Fatal(err, approvals.asked)
	}
	journal := h.journal()
	if strings.Index(journal, "tool_approval") > strings.Index(journal, "tool_intent") {
		t.Error("approval saved after the intent")
	}
	denied := &testTool{name: "write", write: true}
	h = newHarness(t, replies(calls(call("a", "write"))), denied)
	h.agent.SetApprovals(&gate{err: sandbox.ErrDenied})
	if _, err := h.run(t.Context()); !errors.Is(err, sandbox.ErrDenied) || denied.calls.Load() != 0 || len(h.outputs()) != 1 {
		t.Error(err, h.outputs())
	}
}

func TestRetries(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		failure := "server error"
		h := newHarness(t, []models.Step{{Error: &failure}, {Reply: text("")}, {Reply: text("done")}})
		answer, err := h.run(t.Context())
		if err != nil || answer != "done" || strings.Count(h.journal(), `"provider_failure"`) != 2 {
			t.Error(answer, err, h.journal())
		}
		h = newHarness(t, []models.Step{{Error: &failure}, {Error: &failure}, {Error: &failure}})
		_, err = h.run(t.Context())
		var model *models.Error
		if !errors.As(err, &model) || model.Kind != models.RetryExhausted || model.Attempts != 3 ||
			len(h.provider.Requests()) != 3 || !strings.Contains(err.Error(), failure) || !strings.Contains(err.Error(), "3 attempts") {
			t.Error(err)
		}
		if count[protocol.RequestFinishedEvent](h.events) != 1 || finished(t, h.events).Status != "failed" {
			t.Error(h.events)
		}
	})
}

// flaky fails a request after it sends events.
type flaky struct {
	*models.Scripted
	failures []struct {
		text string
		err  error
	}
}

func (f *flaky) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	if len(f.failures) > 0 {
		failure := f.failures[0]
		f.failures = f.failures[1:]
		if err := models.Send(ctx, events, models.TextDeltaEvent{Text: failure.text}); err != nil {
			return models.Reply{}, err
		}
		return models.Reply{}, failure.err
	}
	return f.Scripted.Stream(ctx, request, events)
}

func TestIdleRecoveryKeepsConfirmedText(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h := newHarness(t, replies(text("end")))
		h.agent.provider = &flaky{Scripted: h.provider, failures: []struct {
			text string
			err  error
		}{{"begin ", models.ErrIdleTimeout}, {"lost", models.ProviderError("x")}}}
		answer, err := h.run(t.Context())
		if err != nil || answer != "begin end" {
			t.Fatal(answer, err)
		}
		messages := h.provider.Requests()[0].Messages
		if len(messages) != 3 || messages[1].Text != "begin " || count[protocol.ResponseDiscardedEvent](h.events) != 1 {
			t.Error(messages)
		}
	})
}

func TestSteeringInTurn(t *testing.T) {
	var h *harness
	tool := &testTool{name: "read", run: func(context.Context, string) (string, error) {
		_, err := h.agent.Steering().Queue("turn", SteeringInput{ID: "s1", Text: "also this"})
		return "ok", err
	}}
	h = newHarness(t, replies(calls(call("a", "read")), text("done")), tool)
	if err := h.agent.Steering().Begin("turn"); err != nil {
		t.Fatal(err)
	}
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(h.provider.Requests()[1].Messages[0].Text, "also this") || count[protocol.SteeringAppliedEvent](h.events) != 1 {
		t.Error("not applied")
	}
}

// summarizer is a context pass that recovers by replacing the older messages.
type summarizer struct{ NoContext }

func (summarizer) Recover(_ context.Context, request models.Request, _ []jsontext.Value, _ chan<- Event) (*models.Request, []models.Usage, error) {
	last := request.Messages[len(request.Messages)-1]
	request.Messages = []models.Message{models.AssistantText("summary"), last}
	return &request, []models.Usage{{InputTokens: 1}}, nil
}

func TestContextRecovery(t *testing.T) {
	h := newHarness(t, replies(text("recovered")))
	h.turn.History = []models.Message{models.UserMessage("old"), models.AssistantText("answer")}
	h.store.records = []jsontext.Value{
		mustEncode(map[string]any{"type": "message", "message": h.turn.History[0]}),
		mustEncode(map[string]any{"type": "message", "message": h.turn.History[1]}),
	}
	h.agent.provider = &flaky{Scripted: h.provider, failures: []struct {
		text string
		err  error
	}{{"", models.ErrContextLimit}}}
	h.agent.SetContext(summarizer{})
	answer, err := h.run(t.Context())
	if err != nil || answer != "recovered" {
		t.Fatal(answer, err)
	}
	if count[ContextCommittedEvent](h.events) != 1 || !slices.Contains(h.kinds(), "context_checkpoint") || !slices.Contains(h.kinds(), "continuation") {
		t.Error(h.kinds())
	}
	messages := h.provider.Requests()[0].Messages
	if messages[len(messages)-1].Text != RecoveryContinuationPrompt {
		t.Error(messages)
	}
}

func slim(h *harness) {
	h.agent.SetComposition(Composition{Preset: SourceSlim})
}

type smallContext struct{ NoContext }

func (smallContext) CompactionPolicy() (CompactionPolicy, bool) {
	return CompactionPolicy{TriggerTokens: 300, KeepRecentTokens: 4, SummaryTokens: 100}, true
}

func TestSlimLoop(t *testing.T) {
	read := &testTool{name: "read"}
	h := newHarness(t, replies(calls(call("a", "nothing"), call("b", "read")), text("done")), read)
	slim(h)
	answer, err := h.run(t.Context())
	if err != nil || answer != "done" || read.calls.Load() != 1 {
		t.Fatal(answer, err)
	}
	if got := h.outputs(); len(got) != 2 || !strings.Contains(got[0], `unknown tool "nothing"`) || got[1] != "read" {
		t.Error(got)
	}
}

func TestSlimCompaction(t *testing.T) {
	long := strings.Repeat("word ", 1000)
	h := newHarness(t, replies(text("the summary"), text("answer")))
	slim(h)
	h.agent.SetContext(smallContext{})
	h.turn.History = []models.Message{
		models.UserMessage(long), models.AssistantText(long),
		models.UserMessage("next"), models.AssistantText("short"),
	}
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if h.provider.AssertFinished() != nil {
		t.Fatal("no summary request")
	}
	// The history stays. Only the projection is replaced.
	if len(h.turn.History) != 6 || !slices.Contains(h.kinds(), "pi_session") {
		t.Error(len(h.turn.History), h.kinds())
	}
	view, err := h.agent.SlimContext("system", h.turn.History, h.store.records)
	if err != nil || len(view.View) >= len(h.turn.History) || !strings.Contains(view.View[0].Text, "the summary") {
		t.Error(err, view.View)
	}
}

func TestExec(t *testing.T) {
	bash := &testTool{name: "bash", write: true}
	h := newHarness(t, nil, bash)
	events := make(chan Event, 16)
	output, err := h.agent.ExecHandle().Exec(t.Context(), "ls", h.turn, events)
	if err != nil || output != "bash" || !slices.Equal(h.kinds(), []string{"exec_intent", "exec_outcome"}) {
		t.Error(output, err, h.kinds())
	}
	if _, err := h.agent.Exec(t.Context(), " ", h.turn, events); err == nil {
		t.Error("accepted")
	}
}

type brokenStore struct {
	memoryStore
	after int
}

func (s *brokenStore) Append(record jsontext.Value) error {
	if s.RecordCount() >= s.after {
		return errors.New("disk full")
	}
	return s.memoryStore.Append(record)
}

// A journal that fails stops the turn before a side effect.
func TestStorageFailure(t *testing.T) {
	for after := range 4 {
		tool := &testTool{name: "write", write: true}
		h := newHarness(t, replies(calls(call("a", "write")), text("done")), tool)
		h.turn.Store = &brokenStore{after: after}
		_, err := h.run(t.Context())
		if err == nil || tool.calls.Load() != 0 {
			t.Error(after, err, tool.calls.Load())
		}
		finished(t, h.events)
	}
}

func TestCompletionReminder(t *testing.T) {
	list := []models.Reply{
		calls(call("w", "edit")),
		calls(models.ToolCall{ID: "t", Name: "bash", Arguments: jsontext.Value(`{"command":"go test ./..."}`)}),
	}
	for _, id := range strings.Fields("a b c d e f g h i") {
		list = append(list, calls(call(id, "read")))
	}
	h := newHarness(t, replies(append(list, text("done"))...),
		&testTool{name: "edit", write: true}, &testTool{name: "bash", write: true}, &testTool{name: "read"})
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	var reminded []int
	for i, request := range h.provider.Requests() {
		if request.Messages[len(request.Messages)-1].Text == completionReminder {
			reminded = append(reminded, i)
		}
	}
	// The check is request 2, so request 10 is the first one with the reminder.
	if !slices.Equal(reminded, []int{9}) || strings.Contains(h.journal(), "Host reminder") {
		t.Error(reminded)
	}
}

func TestSlimMidTurnCompaction(t *testing.T) {
	long := strings.Repeat("word ", 1000)
	tool := &testTool{name: "read", run: func(context.Context, string) (string, error) { return long, nil }}
	h := newHarness(t, replies(calls(call("a", "read")), text("the summary"), text("done"), text("end summary")), tool)
	slim(h)
	h.agent.SetContext(smallContext{})
	if answer, err := h.run(t.Context()); err != nil || answer != "done" {
		t.Fatal(answer, err)
	}
	if h.provider.AssertFinished() != nil || !slices.Contains(h.kinds(), "continuation") {
		t.Error(h.kinds())
	}
	last := h.provider.Requests()[2].Messages
	if !strings.Contains(last[0].Text, "the summary") || last[len(last)-1].Text != CompactionContinuationPrompt {
		t.Error(last)
	}
}

type parallelContext struct{ smallContext }

func (parallelContext) ParallelCompaction() bool { return true }

// bySystem answers summary requests apart, because the summary job and the
// main request run at the same time.
type bySystem struct {
	*models.Scripted
	summaries atomic.Int32
}

func (p *bySystem) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	if request.System == pi.SummarySystem {
		p.summaries.Add(1)
		return text("the summary"), nil
	}
	return p.Scripted.Stream(ctx, request, events)
}

func TestSlimParallelCompaction(t *testing.T) {
	long := strings.Repeat("word ", 1000)
	h := newHarness(t, replies(text("answer")))
	slim(h)
	provider := &bySystem{Scripted: h.provider}
	h.agent.provider = provider
	h.agent.SetContext(parallelContext{})
	h.turn.History = []models.Message{
		models.UserMessage(long), models.AssistantText(long),
		models.UserMessage("next"), models.AssistantText("short"),
	}
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	// The main request does not wait for the summary.
	if sent := h.provider.Requests()[0].Messages; len(sent) != 5 {
		t.Error(len(sent))
	}
	view, err := h.agent.SlimContext("system", h.turn.History, h.store.records)
	if err != nil || provider.summaries.Load() == 0 || !strings.Contains(view.View[0].Text, "the summary") {
		t.Error(err, provider.summaries.Load(), view.View[0].Text)
	}
	if last := view.View[len(view.View)-1]; last.Text != "answer" {
		t.Error(last)
	}
}

type hook struct {
	err error
	log []string
}

func (h *hook) BeforeToolCall(_ context.Context, call models.ToolCall) error {
	h.log = append(h.log, "before "+call.ID)
	return h.err
}

func (h *hook) AfterToolCall(_ context.Context, call models.ToolCall, result string, isError bool) {
	h.log = append(h.log, fmt.Sprint("after ", call.ID, " ", result, " ", isError))
}

func TestHooks(t *testing.T) {
	tool := &testTool{name: "write", write: true}
	h := newHarness(t, replies(calls(call("a", "write")), text("done")), tool)
	seen := &hook{}
	h.agent.SetHooks([]ToolHook{seen})
	if _, err := h.run(t.Context()); err != nil || !slices.Equal(seen.log, []string{"before a", "after a write false"}) {
		t.Error(err, seen.log)
	}
	h = newHarness(t, replies(calls(call("a", "write"))), tool)
	h.agent.SetHooks([]ToolHook{&hook{err: sandbox.ErrDenied}})
	if _, err := h.run(t.Context()); err == nil || tool.calls.Load() != 1 || len(h.outputs()) != 1 {
		t.Error(err, h.outputs())
	}
}

func TestSideComplete(t *testing.T) {
	h := newHarness(t, replies(text("aside"), calls(call("a", "read")), text("<|DSML|x")))
	events := make(chan Event, 64)
	history := []models.Message{models.UserMessage("old")}
	reply, err := h.agent.SideComplete(t.Context(), "system", history, "why", h.store, events, "btw")
	if err != nil || reply.Text != "aside" || len(history) != 1 {
		t.Fatal(err, reply.Text)
	}
	request := h.provider.Requests()[0]
	if len(request.Tools) != 0 || len(request.Messages) != 2 || !strings.Contains(h.journal(), `"source":"btw"`) {
		t.Error(request, h.journal())
	}
	for range 2 {
		if _, err := h.agent.SideComplete(t.Context(), "system", nil, "why", h.store, events, "btw"); err == nil {
			t.Error("accepted a tool call")
		}
	}
}

// partial sends text and then waits for the cancellation.
type partial struct {
	*models.Scripted
	sent context.CancelFunc
}

func (p partial) Stream(ctx context.Context, _ models.Request, events chan<- models.Event) (models.Reply, error) {
	if err := models.Send(ctx, events, models.TextDeltaEvent{Text: "half"}); err != nil {
		return models.Reply{}, err
	}
	p.sent()
	<-ctx.Done()
	return models.Reply{}, models.ErrCancelled
}

func TestCancelKeepsPartialText(t *testing.T) {
	for _, preset := range []Source{SourceRegular, SourceSlim} {
		ctx, cancel := context.WithCancel(t.Context())
		h := newHarness(t, nil)
		h.agent.SetComposition(Composition{Preset: preset})
		// The cancellation comes after the engine takes the text.
		events := make(chan Event)
		done := make(chan struct{})
		go func() {
			defer close(done)
			for event := range events {
				if event.EventName() == "text_delta" {
					cancel()
				}
			}
		}()
		h.agent.provider = partial{h.provider, func() {}}
		_, err := h.agent.Run(ctx, h.turn, events)
		close(events)
		<-done
		if err == nil || !strings.Contains(h.journal(), `"half"`) {
			t.Error(preset, err, h.journal())
		}
	}
}

// recovery is a context pass with a fixed recovery result.
type recovery struct {
	NoContext
	err     error
	nothing bool
}

func (r recovery) Recover(ctx context.Context, request models.Request, records []jsontext.Value, events chan<- Event) (*models.Request, []models.Usage, error) {
	if r.err != nil || r.nothing {
		return nil, nil, r.err
	}
	return summarizer{}.Recover(ctx, request, records, events)
}

func TestContextRecoveryIsBounded(t *testing.T) {
	type failure = struct {
		text string
		err  error
	}
	wrapped := &models.Error{Kind: models.RetryExhausted, Attempts: 2, Source: models.ErrContextLimit}
	for _, test := range []struct {
		name     string
		failures []error
		context  recovery
		want     string
		calls    int
	}{
		{"wrapped limit", []error{wrapped}, recovery{}, "", 1},
		{"second limit", []error{models.ErrContextLimit, models.ErrContextLimit}, recovery{}, "context", 0},
		{"summary limit", []error{models.ErrContextLimit}, recovery{err: models.ErrContextLimit}, "summary input still exceeds", 0},
		{"summary failure", []error{models.ErrContextLimit}, recovery{err: models.ProviderError("x")}, "forced summary could not be produced", 0},
		{"nothing older", []error{models.ErrContextLimit}, recovery{nothing: true}, "no older interaction", 0},
	} {
		t.Run(test.name, func(t *testing.T) {
			h := newHarness(t, replies(text("recovered")))
			h.turn.History = []models.Message{models.UserMessage("old"), models.AssistantText("answer")}
			for _, message := range h.turn.History {
				h.store.records = append(h.store.records, mustEncode(map[string]any{"type": "message", "message": message}))
			}
			provider := &flaky{Scripted: h.provider}
			for _, err := range test.failures {
				provider.failures = append(provider.failures, failure{"", err})
			}
			h.agent.provider = provider
			h.agent.SetContext(test.context)
			_, err := h.run(t.Context())
			if test.want == "" && err != nil || test.want != "" && (err == nil || !strings.Contains(err.Error(), test.want)) {
				t.Fatal(err)
			}
			if len(h.provider.Requests()) != test.calls || len(provider.failures) != 0 {
				t.Fatal(len(h.provider.Requests()), len(provider.failures))
			}
		})
	}
}
