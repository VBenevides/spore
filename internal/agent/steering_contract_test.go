package agent

import (
	"context"
	"fmt"
	"slices"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestSteeringPersistsOnceAfterToolOutcome(t *testing.T) {
	var h *harness
	tool := &testTool{name: "mutate", write: true, run: func(context.Context, string) (string, error) {
		for range 2 {
			applied, err := h.agent.Steering().Queue("turn", SteeringInput{ID: "one", Text: "Preserve the public interface"})
			if err != nil || applied {
				return "", fmt.Errorf("pending steering was not idempotent: %v, %v", applied, err)
			}
		}
		return "changed once", nil
	}}
	h = newHarness(t, replies(calls(call("mutation", "mutate")), text("final")), tool)
	if err := h.agent.Steering().Begin("turn"); err != nil {
		t.Fatal(err)
	}
	answer, err := h.run(t.Context())
	if err != nil || answer != "final" || tool.calls.Load() != 1 || count[protocol.SteeringAppliedEvent](h.events) != 1 {
		t.Fatal(answer, err, tool.calls.Load())
	}
	kinds := h.kinds()
	outcome, steering := slices.Index(kinds, "tool_outcome"), slices.Index(kinds, "steering")
	if outcome < 0 || steering <= outcome || strings.Count(h.journal(), `"type":"steering"`) != 1 {
		t.Error("steering preceded the tool outcome or repeated", kinds)
	}
	users := 0
	for _, message := range h.provider.Requests()[1].Messages {
		if message.Role == "user" {
			users++
			if !strings.Contains(message.Text, "Preserve the public interface") {
				t.Error("steering was not included", message.Text)
			}
		}
	}
	if users != 1 {
		t.Error("steering created an extra user message", users)
	}
	for _, event := range h.events {
		if applied, ok := event.(protocol.SteeringAppliedEvent); ok && applied.ID != "one" {
			t.Error("wrong steering identity", applied)
		}
	}
	if _, err := h.agent.Steering().Queue("turn", SteeringInput{ID: "late", Text: "late"}); err == nil {
		t.Error("steering accepted after the turn")
	}
}

func TestStreamingSteeringBoundaryAndFailedSync(t *testing.T) {
	for _, fail := range []bool{false, true} {
		synctest.Test(t, func(t *testing.T) {
			steps := replies(text("first"), text("second"))
			steps[0].DelayMS = 50
			h := newHarness(t, steps)
			if fail {
				h.turn.Store = &rejectRecordStore{reject: "steering"}
			}
			if err := h.agent.Steering().Begin("turn"); err != nil {
				t.Fatal(err)
			}
			queued := make(chan error, 1)
			time.AfterFunc(time.Millisecond, func() {
				if len(h.provider.Requests()) != 1 {
					queued <- fmt.Errorf("provider request did not start")
					return
				}
				_, err := h.agent.Steering().Queue("turn", SteeringInput{ID: "one", Text: "Also inspect tests"})
				queued <- err
			})
			answer, err := h.run(t.Context())
			if queuedErr := <-queued; queuedErr != nil {
				t.Fatal(queuedErr)
			}
			if fail {
				if err == nil || !strings.Contains(err.Error(), "injected storage failure") ||
					count[protocol.SteeringAppliedEvent](h.events) != 0 || count[protocol.SteeringRejectedEvent](h.events) == 0 {
					t.Error("failed sync applied steering", err)
				}
			} else if err != nil || answer != "second" || len(h.provider.Requests()) != 2 {
				t.Error(answer, err, len(h.provider.Requests()))
			}
		})
	}
}

func TestPendingSteeringIsScopedBoundedAndImmutable(t *testing.T) {
	var steering Steering
	if err := steering.Begin("turn"); err != nil {
		t.Fatal(err)
	}
	for index := range 8 {
		if _, err := steering.Queue("turn", SteeringInput{ID: fmt.Sprintf("input-%d", index), Text: "text"}); err != nil {
			t.Fatal(err)
		}
	}
	for _, c := range []struct{ turn, id, text string }{
		{"turn", "overflow", "text"}, {"other", "one", "text"}, {"turn", "input-0", "different"},
	} {
		if _, err := steering.Queue(c.turn, SteeringInput{ID: c.id, Text: c.text}); err == nil {
			t.Error("invalid pending input was accepted", c)
		}
	}
	if pending := steering.Finish(); len(pending) != 8 {
		t.Error("pending inputs changed", pending)
	}
}
