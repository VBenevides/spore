package agent

import (
	"context"
	"encoding/json/v2"
	"errors"
	"reflect"
	"slices"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const failedText = "failed answer 🦀"
const failedReasoning = "failed reasoning 🦀"

type retryOutcome struct {
	reply models.Reply
	err   error
}

type retryProvider struct {
	*models.Scripted
	outcomes []retryOutcome
	requests []models.Request
	partial  bool
}

func (p *retryProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	var copy models.Request
	if err := json.Unmarshal(mustEncode(request), &copy); err != nil {
		return models.Reply{}, err
	}
	p.requests = append(p.requests, copy)
	if len(p.outcomes) == 0 {
		return models.Reply{}, models.InvalidError("unexpected model attempt")
	}
	outcome := p.outcomes[0]
	p.outcomes = p.outcomes[1:]
	var incomplete *models.Error
	if errors.As(outcome.err, &incomplete) && incomplete.Kind == models.IncompleteToolCall {
		if err := models.Send(ctx, events, models.ToolCallReadyEvent{Call: call("must-not-run", "write")}); err != nil {
			return models.Reply{}, err
		}
	}
	if outcome.err != nil && p.partial {
		for _, event := range []models.Event{models.ReasoningDeltaEvent{Text: failedReasoning}, models.TextDeltaEvent{Text: failedText}} {
			if err := models.Send(ctx, events, event); err != nil {
				return models.Reply{}, err
			}
		}
	}
	return outcome.reply, outcome.err
}

func retryHarness(t *testing.T, partial bool, outcomes []retryOutcome, tools ...Tool) (*harness, *retryProvider) {
	t.Helper()
	h := newHarness(t, nil, tools...)
	provider := &retryProvider{Scripted: models.NewScripted(nil), partial: partial, outcomes: slices.Clone(outcomes)}
	h.agent.provider = provider
	return h, provider
}

func retrySuccess() retryOutcome { return retryOutcome{reply: text("recovered")} }
func retryFailure() retryOutcome {
	return retryOutcome{err: models.ProviderError("Provider returned an error in payload")}
}
func retryIdle() retryOutcome { return retryOutcome{err: models.ErrIdleTimeout} }

func journalRows(t *testing.T, h *harness, kind string) []map[string]any {
	t.Helper()
	var rows []map[string]any
	for _, record := range h.store.records {
		if RecordKind(record) != kind {
			continue
		}
		var row map[string]any
		if err := json.Unmarshal(record, &row); err != nil {
			t.Fatal(err)
		}
		rows = append(rows, row)
	}
	return rows
}

func assistantRows(t *testing.T, h *harness) []map[string]any {
	t.Helper()
	var out []map[string]any
	for _, row := range journalRows(t, h, "message") {
		message := row["message"].(map[string]any)
		if message["role"] == "assistant" {
			out = append(out, message)
		}
	}
	return out
}

func runWithEventHook(ctx context.Context, h *harness, hook func(Event)) (string, error) {
	events := make(chan Event)
	done := make(chan struct{})
	go func() {
		defer close(done)
		for event := range events {
			h.events = append(h.events, event)
			hook(event)
		}
	}()
	answer, err := h.agent.Run(ctx, h.turn, events)
	close(events)
	<-done
	return answer, err
}

func TestBusyAndEmptyRepliesRecoverWithinOneTurn(t *testing.T) {
	for _, outcomes := range [][]retryOutcome{
		{{err: models.ErrStoreBusy}, {err: models.ErrStoreBusy}, retrySuccess()},
		{{}, {reply: models.Reply{Text: "  \n", Reasoning: "thinking only"}}, retrySuccess()},
	} {
		synctest.Test(t, func(t *testing.T) {
			h, provider := retryHarness(t, false, outcomes)
			answer, err := h.run(t.Context())
			if err != nil || answer != "recovered" || len(provider.requests) != 3 || len(h.turn.History) != 2 {
				t.Fatal(answer, err, len(provider.requests), len(h.turn.History))
			}
			notices := 0
			for _, event := range h.events {
				if event, ok := event.(protocol.NoticeEvent); ok && strings.HasPrefix(event.Message, "Retrying request (") {
					notices++
				}
			}
			terminal := finished(t, h.events)
			if notices != 2 || terminal.Status != "completed" || terminal.Text != "recovered" {
				t.Error(notices, terminal)
			}
		})
	}
}

func TestBusyAndEmptyRepliesHonorConfiguredRetryBudget(t *testing.T) {
	for _, retries := range []int{0, 2} {
		for _, busy := range []bool{false, true} {
			synctest.Test(t, func(t *testing.T) {
				outcomes := make([]retryOutcome, retries+1)
				if busy {
					for i := range outcomes {
						outcomes[i].err = models.ErrStoreBusy
					}
				}
				h, provider := retryHarness(t, false, outcomes)
				if err := h.agent.SetRetries(retries); err != nil {
					t.Fatal(err)
				}
				_, err := h.run(t.Context())
				var exhausted *models.Error
				if !errors.As(err, &exhausted) || exhausted.Kind != models.RetryExhausted || exhausted.Attempts != retries+1 ||
					len(provider.requests) != retries+1 || len(assistantRows(t, h)) != 0 {
					t.Fatal(retries, busy, err, len(provider.requests))
				}
				terminal := finished(t, h.events)
				if terminal.Status != "failed" || !strings.Contains(terminal.Text, "attempts") {
					t.Error(terminal)
				}
				if !busy && len(journalRows(t, h, "usage")) != retries+1 {
					t.Error("empty billed replies lost usage records")
				}
			})
		}
	}
}

func TestRetryDiscardPreservesRequestsAndHistory(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, provider := retryHarness(t, true, []retryOutcome{retryFailure(), retryFailure(), retrySuccess()})
		h.turn.History = []models.Message{models.UserMessage("earlier constraint")}
		h.turn.System = "constraint"
		answer, err := h.run(t.Context())
		if err != nil || answer != "recovered" || len(provider.requests) != 3 || len(h.turn.History) != 3 || strings.Contains(h.journal(), "failed answer") {
			t.Fatal(answer, err, len(provider.requests))
		}
		for _, request := range provider.requests[1:] {
			if !reflect.DeepEqual(request, provider.requests[0]) {
				t.Error("ordinary retry changed the request")
			}
		}
		if count[protocol.ResponseDiscardedEvent](h.events) != 2 || finished(t, h.events).Status != "completed" {
			t.Error("wrong retry events")
		}
		for _, event := range h.events {
			if discard, ok := event.(protocol.ResponseDiscardedEvent); ok &&
				(discard.TextBytes != uint(len(failedText)) || discard.ReasoningBytes != uint(len(failedReasoning))) {
				t.Error(discard)
			}
		}
	})
}

func TestRejectedAndPermanentModelErrorsDoNotRetry(t *testing.T) {
	longWait := 120 * time.Second
	var failures []error
	for _, status := range []int{401, 403, 400, 404, 402, 429} {
		failures = append(failures, &models.Error{Kind: models.ProviderRejected, Status: status, Message: "fixture"})
	}
	failures = append(failures, &models.Error{Kind: models.ProviderRejected, Status: 503, Message: "fixture", RetryAfter: &longWait},
		models.ErrQuota, models.InvalidError("fixture"), models.ErrContextLimit)
	for _, failure := range failures {
		h, provider := retryHarness(t, false, []retryOutcome{{err: failure}})
		if _, err := h.run(t.Context()); err == nil || len(provider.requests) != 1 {
			t.Error("permanent error retried", failure, err, len(provider.requests))
		}
	}
}

func TestCancellationInterruptsAllRetryBackoffs(t *testing.T) {
	for _, failure := range []error{models.ErrStoreBusy, retryFailure().err, &models.Error{Kind: models.IncompleteToolCall}} {
		synctest.Test(t, func(t *testing.T) {
			h, provider := retryHarness(t, false, []retryOutcome{{err: failure}})
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			_, err := runWithEventHook(ctx, h, func(event Event) {
				if activity, ok := event.(protocol.RequestActivityEvent); ok && activity.Activity == protocol.Retrying {
					cancel()
				}
			})
			if err == nil || len(provider.requests) != 1 || finished(t, h.events).Status != "cancelled" {
				t.Error("retry continued after cancellation", failure, err, len(provider.requests))
			}
		})
	}
}

func TestCompletedToolsAreNotReplayedByRetries(t *testing.T) {
	for _, failure := range []retryOutcome{retryFailure(), retryIdle()} {
		synctest.Test(t, func(t *testing.T) {
			write := &testTool{name: "write", write: true, run: func(context.Context, string) (string, error) { return "written", nil }}
			h, provider := retryHarness(t, false, []retryOutcome{{reply: calls(call("one", "write"))}, failure, retrySuccess()}, write)
			if _, err := h.run(t.Context()); err != nil || write.calls.Load() != 1 || len(journalRows(t, h, "tool_outcome")) != 1 || len(provider.requests) != 3 {
				t.Fatal(err, write.calls.Load(), len(provider.requests))
			}
			found := false
			for _, message := range provider.requests[2].Messages {
				if message.ToolCallID != nil && *message.ToolCallID == "one" && message.Text == "written" {
					found = true
				}
			}
			if !found {
				t.Error("completed tool outcome was lost")
			}
		})
	}
}

func TestEmptyReplyDiagnosticsAndRejectedStatus(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, _ := retryHarness(t, false, []retryOutcome{{reply: models.Reply{StopReason: "refusal"}}, {}, {}})
		if _, err := h.run(t.Context()); err == nil {
			t.Fatal("empty final replies completed")
		}
		kinds := h.kinds()
		failure, timing := slices.Index(kinds, "turn_failure"), slices.Index(kinds, "interaction_timing")
		if failure < 0 || timing <= failure {
			t.Error("timing preceded failure", kinds)
		}
		empties, failures := journalRows(t, h, "empty_reply"), journalRows(t, h, "provider_failure")
		if len(empties) != 3 || empties[0]["stop_reason"] != "refusal" || len(failures) != 3 {
			t.Fatal(empties, failures)
		}
		if failures[0]["attempt"] != float64(1) || failures[0]["will_retry"] != true ||
			failures[0]["error"].(map[string]any)["kind"] != "empty_reply" || failures[2]["will_retry"] != false {
			t.Error(failures)
		}
		terminal := journalRows(t, h, "turn_failure")[0]["error"].(map[string]any)
		if terminal["kind"] != "retry_exhausted" || terminal["attempts"] != float64(3) || terminal["source"].(map[string]any)["kind"] != "empty_reply" {
			t.Error(terminal)
		}
	})
	h, provider := retryHarness(t, false, []retryOutcome{{err: &models.Error{Kind: models.ProviderRejected, Status: 400, Message: "Claude subscription HTTP 400: invalid request"}}})
	if _, err := h.run(t.Context()); err == nil || len(provider.requests) != 1 {
		t.Fatal(err, len(provider.requests))
	}
	failures := journalRows(t, h, "provider_failure")
	if len(failures) != 1 || failures[0]["will_retry"] != false {
		t.Fatal(failures)
	}
	diagnostic := failures[0]["error"].(map[string]any)
	if diagnostic["kind"] != "provider_rejected" || diagnostic["http_status"] != float64(400) || !strings.Contains(diagnostic["message"].(string), "invalid request") {
		t.Error(diagnostic)
	}
}
