package agent

import (
	"context"
	"errors"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// trace records the execution boundaries of tools and how many run together.
type trace struct {
	mu           sync.Mutex
	log          []string
	active, most int
}

func (tr *trace) tool(name string, parallel bool, body func(context.Context) error) *testTool {
	return &testTool{name: name, parallel: parallel, run: func(ctx context.Context, _ string) (string, error) {
		tr.mu.Lock()
		tr.log = append(tr.log, name+":start")
		tr.active++
		tr.most = max(tr.most, tr.active)
		tr.mu.Unlock()
		var err error
		if body != nil {
			err = body(ctx)
		}
		tr.mu.Lock()
		tr.log = append(tr.log, name+":end")
		tr.active--
		tr.mu.Unlock()
		return name + " done", err
	}}
}

func pause40(context.Context) error {
	time.Sleep(40 * time.Millisecond)
	return nil
}

func recordIDs(t *testing.T, h *harness, kind string) []string {
	t.Helper()
	var out []string
	for _, row := range journalRows(t, h, kind) {
		out = append(out, row["id"].(string))
	}
	return out
}

// outcomes are the text and error flag of each tool outcome.
func outcomes(t *testing.T, h *harness) (texts []string, failed []bool) {
	t.Helper()
	for _, row := range journalRows(t, h, "tool_outcome") {
		message := row["message"].(map[string]any)
		text, _ := message["text"].(string)
		isError, _ := message["is_error"].(bool)
		texts, failed = append(texts, text), append(failed, isError)
	}
	return texts, failed
}

func TestReadOnlyToolsOverlapOnlyWhenParallelSafe(t *testing.T) {
	for _, parallel := range []bool{true, false} {
		synctest.Test(t, func(t *testing.T) {
			tr := &trace{}
			h := newHarness(t, replies(calls(call("a", "read_a"), call("b", "read_b")), text("done")),
				tr.tool("read_a", parallel, pause40), tr.tool("read_b", parallel, pause40))
			if answer, err := h.run(t.Context()); err != nil || answer != "done" {
				t.Fatal(answer, err)
			}
			want := 1
			if parallel {
				want = 2
			}
			if tr.most != want || !slices.Equal(recordIDs(t, h, "tool_outcome"), []string{"a", "b"}) {
				t.Error(parallel, tr.most, tr.log)
			}
		})
	}
}

func TestCompletionOrderDoesNotChangeTheRecordOrder(t *testing.T) {
	tr := &trace{}
	second := make(chan struct{})
	h := newHarness(t, replies(calls(call("a", "read_a"), call("b", "read_b")), text("done")),
		tr.tool("read_a", true, func(context.Context) error { <-second; time.Sleep(10 * time.Millisecond); return nil }),
		tr.tool("read_b", true, func(context.Context) error { close(second); return nil }))
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	ends := slices.DeleteFunc(slices.Clone(tr.log), func(s string) bool { return !strings.HasSuffix(s, ":end") })
	if !slices.Equal(ends, []string{"read_b:end", "read_a:end"}) {
		t.Fatal(tr.log)
	}
	order := []string{"a", "b"}
	var history, started, finished, timed []string
	for _, message := range h.turn.History {
		if message.Role == "tool" {
			history = append(history, *message.ToolCallID)
		}
	}
	for _, event := range h.events {
		switch event := event.(type) {
		case protocol.ToolStartedEvent:
			started = append(started, event.ID)
		case protocol.ToolFinishedEvent:
			finished = append(finished, event.ID)
		case protocol.ToolTimingEvent:
			timed = append(timed, event.ID)
		}
	}
	for _, got := range [][]string{recordIDs(t, h, "tool_intent"), recordIDs(t, h, "tool_outcome"), history, started, finished, timed} {
		if !slices.Equal(got, order) {
			t.Error(got)
		}
	}
}

func TestDelayedOutcomesAreMeasuredOnce(t *testing.T) {
	for _, failure := range []error{nil, &sandbox.Error{Kind: sandbox.KindFailed, Message: "fixture failure"}, sandbox.ErrCancelled} {
		synctest.Test(t, func(t *testing.T) {
			tr := &trace{}
			h := newHarness(t, replies(calls(call("delayed", "read")), text("done")),
				tr.tool("read", false, func(context.Context) error { time.Sleep(20 * time.Millisecond); return failure }))
			if _, err := h.run(t.Context()); err != nil {
				t.Fatal(failure, err)
			}
			finishes, timings := 0, 0
			for _, event := range h.events {
				switch event := event.(type) {
				case protocol.ToolFinishedEvent:
					finishes++
					if event.ID != "delayed" || event.IsError != (failure != nil) {
						t.Error(failure, event)
					}
				case protocol.ToolTimingEvent:
					timings++
					if event.ID != "delayed" || event.Name != "read" || event.DurationMS < 10 {
						t.Error(failure, event)
					}
				}
			}
			if finishes != 1 || timings != 1 {
				t.Error(failure, finishes, timings)
			}
		})
	}
}

// A mutating tool is a barrier even when it claims to be parallel safe.
func TestMutationClaimingParallelSafetyIsABarrier(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		tr := &trace{}
		mutate := tr.tool("mutate", true, pause40)
		mutate.write = true
		h := newHarness(t, replies(calls(call("a", "read_a"), call("m", "mutate"), call("b", "read_b")), text("done")),
			tr.tool("read_a", true, pause40), mutate, tr.tool("read_b", true, pause40))
		if _, err := h.run(t.Context()); err != nil {
			t.Fatal(err)
		}
		want := []string{"read_a:start", "read_a:end", "mutate:start", "mutate:end", "read_b:start", "read_b:end"}
		order := []string{"a", "m", "b"}
		if !slices.Equal(tr.log, want) || !slices.Equal(recordIDs(t, h, "tool_intent"), order) || !slices.Equal(recordIDs(t, h, "tool_outcome"), order) {
			t.Error(tr.log)
		}
	})
}

func TestBatchedCheckWaitsForTheEdit(t *testing.T) {
	for _, failure := range []error{nil, &sandbox.Error{Kind: sandbox.KindFailed, Message: "edit failed"}, sandbox.ErrDenied} {
		synctest.Test(t, func(t *testing.T) {
			tr := &trace{}
			edit := tr.tool("edit", false, func(context.Context) error { time.Sleep(40 * time.Millisecond); return failure })
			bash := tr.tool("bash", false, nil)
			edit.write, bash.write = true, true
			h := newHarness(t, replies(calls(call("edit-1", "edit"), call("check-1", "bash")), text("done")), edit, bash)
			if _, err := h.run(t.Context()); err != nil {
				t.Fatal(failure, err)
			}
			_, failed := outcomes(t, h)
			if !slices.Equal(tr.log, []string{"edit:start", "edit:end", "bash:start", "bash:end"}) ||
				!slices.Equal(failed, []bool{failure != nil, false}) || h.provider.AssertFinished() != nil {
				t.Error(failure, tr.log, failed)
			}
		})
	}
}

func TestReadersOverlapOnlyAfterTheMutation(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		tr := &trace{}
		edit := tr.tool("edit", false, pause40)
		edit.write = true
		h := newHarness(t, replies(calls(call("m", "edit"), call("a", "read_a"), call("b", "read_b")), text("done")),
			edit, tr.tool("read_a", true, pause40), tr.tool("read_b", true, pause40))
		if _, err := h.run(t.Context()); err != nil {
			t.Fatal(err)
		}
		if len(tr.log) != 6 || !slices.Equal(tr.log[:2], []string{"edit:start", "edit:end"}) ||
			!strings.HasSuffix(tr.log[2], ":start") || !strings.HasSuffix(tr.log[3], ":start") {
			t.Error(tr.log)
		}
	})
}

func TestToolErrorDoesNotCancelSiblings(t *testing.T) {
	tr := &trace{}
	h := newHarness(t, replies(calls(call("a", "read_a"), call("b", "read_b")), text("done")),
		tr.tool("read_a", true, func(context.Context) error {
			return &sandbox.Error{Kind: sandbox.KindDenied, Message: "fixture read failed"}
		}),
		tr.tool("read_b", true, nil))
	if answer, err := h.run(t.Context()); err != nil || answer != "done" {
		t.Fatal(answer, err)
	}
	texts, failed := outcomes(t, h)
	if !slices.Equal(recordIDs(t, h, "tool_outcome"), []string{"a", "b"}) || !slices.Equal(failed, []bool{true, false}) ||
		!strings.Contains(texts[0], "fixture read failed") {
		t.Error(texts, failed)
	}
}

func TestDenyingHookStopsBeforeIntent(t *testing.T) {
	edit, bash := &testTool{name: "edit", write: true}, &testTool{name: "bash", write: true}
	h := newHarness(t, replies(calls(call("edit-1", "edit"), call("check-1", "bash"))), edit, bash)
	seen := &hook{err: &sandbox.Error{Kind: sandbox.KindDenied, Message: "hook denied"}}
	h.agent.SetHooks([]ToolHook{seen})
	_, err := h.run(t.Context())
	if err == nil || !strings.Contains(err.Error(), "hook denied") || edit.calls.Load()+bash.calls.Load() != 0 {
		t.Fatal(err)
	}
	texts, failed := outcomes(t, h)
	if !slices.Equal(seen.log, []string{"before edit-1"}) || len(recordIDs(t, h, "tool_intent")) != 0 ||
		len(texts) == 0 || !failed[0] || !strings.Contains(texts[0], "tool call not executed") || h.provider.AssertFinished() != nil {
		t.Error(seen.log, texts, failed)
	}
}

// earlyProvider reports a ready call before it returns the final reply.
type earlyProvider struct {
	*models.Scripted
	calls     []models.ToolCall
	truncated bool
	started   func() int32
	requests  atomic.Int32
}

func (p *earlyProvider) Stream(ctx context.Context, _ models.Request, events chan<- models.Event) (models.Reply, error) {
	if p.requests.Add(1) > 1 {
		return text("done"), nil
	}
	if err := models.Send(ctx, events, models.ToolCallReadyEvent{Call: p.calls[0]}); err != nil {
		return models.Reply{}, err
	}
	time.Sleep(30 * time.Millisecond)
	if p.started() != 0 {
		return models.Reply{}, models.InvalidError("tool started before the final stop reason")
	}
	reply := calls(p.calls...)
	reply.Truncated = p.truncated
	return reply, nil
}

func earlyHarness(t *testing.T, truncated bool, search *testTool, others ...*testTool) *harness {
	t.Helper()
	tools := []Tool{search}
	list := []models.ToolCall{call("early", search.name)}
	for _, other := range others {
		tools = append(tools, other)
		list = append(list, call("regular", other.name))
	}
	h := newHarness(t, nil, tools...)
	h.agent.provider = &earlyProvider{Scripted: models.NewScripted(nil), calls: list, truncated: truncated, started: search.calls.Load}
	return h
}

func TestReadyToolWaitsForTheFinalStopReason(t *testing.T) {
	for _, truncated := range []bool{false, true} {
		search := &testTool{name: "search", parallel: true, soon: true}
		h := earlyHarness(t, truncated, search)
		if answer, err := h.run(t.Context()); err != nil || answer != "done" {
			t.Fatal(truncated, answer, err)
		}
		texts, failed := outcomes(t, h)
		if truncated {
			if search.calls.Load() != 0 || len(recordIDs(t, h, "tool_intent")) != 0 || !failed[0] || !strings.Contains(texts[0], "arguments may be truncated") {
				t.Error(texts, failed)
			}
		} else if search.calls.Load() != 1 || !slices.Equal(recordIDs(t, h, "tool_outcome"), []string{"early"}) || !strings.Contains(texts[0], "search") {
			t.Error(texts)
		}
	}
}

// Cancellation releases the engine even when an adopted tool ignores it. A
// sibling that honors cancellation ends before the run returns.
func TestCancellationReleasesAdoptedTools(t *testing.T) {
	for _, mixed := range []bool{false, true} {
		ctx, cancel := context.WithCancel(t.Context())
		release := make(chan struct{})
		var siblingDone atomic.Bool
		search := &testTool{name: "search", parallel: true, soon: true, run: func(context.Context, string) (string, error) {
			time.AfterFunc(50*time.Millisecond, cancel)
			<-release
			return "late", nil
		}}
		var others []*testTool
		if mixed {
			others = append(others, &testTool{name: "sibling", parallel: true, run: func(ctx context.Context, _ string) (string, error) {
				<-ctx.Done()
				siblingDone.Store(true)
				return "", ctx.Err()
			}})
		}
		h := earlyHarness(t, false, search, others...)
		result := make(chan error, 1)
		go func() {
			_, err := h.run(ctx)
			result <- err
		}()
		select {
		case err := <-result:
			var stopped *StoppedError
			if !errors.As(err, &stopped) || search.calls.Load() != 1 || siblingDone.Load() != mixed || len(journalRows(t, h, "tool_outcome")) != 0 {
				t.Error(mixed, err, siblingDone.Load(), h.journal())
			}
		case <-time.After(2 * time.Second):
			t.Error("cancellation did not release the engine", mixed)
		}
		close(release)
		cancel()
	}
}

func TestCompletionBeforeCancellationKeepsItsResult(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	search := &testTool{name: "search", parallel: true, soon: true}
	h := earlyHarness(t, false, search)
	answer, err := h.run(ctx)
	cancel()
	texts, _ := outcomes(t, h)
	if err != nil || answer != "done" || search.calls.Load() != 1 || len(texts) != 1 || !strings.Contains(texts[0], "search") {
		t.Error(answer, err, texts)
	}
}
