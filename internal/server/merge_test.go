package server

import (
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/protocol"
)

// drainMerged handles queued events as the serve loop does.
func drainMerged(events chan agent.Event) []agent.Event {
	var handled []agent.Event
	var next agent.Event
	for event := <-events; event != nil; event = next {
		var merged agent.Event
		merged, next = mergeDeltas(event, events)
		handled = append(handled, merged)
		if next == nil && len(events) > 0 {
			next = <-events
		}
	}
	return handled
}

func TestMergeDeltasKeepsOrderAndKinds(t *testing.T) {
	events := make(chan agent.Event, 16)
	for _, event := range []agent.Event{
		protocol.ReasoningDeltaEvent{Text: "think "}, protocol.ReasoningDeltaEvent{Text: "more"},
		protocol.TextDeltaEvent{Text: "界"}, protocol.TextDeltaEvent{Text: " e\u0301"},
		protocol.NoticeEvent{Message: "note"},
		protocol.TextDeltaEvent{Text: "after"},
		protocol.ResponseDiscardedEvent{TextBytes: 5},
		protocol.TextDeltaEvent{Text: "retry"},
		protocol.TurnFinishedEvent{Status: "completed"},
	} {
		events <- event
	}
	got := drainMerged(events)
	want := []agent.Event{
		protocol.ReasoningDeltaEvent{Text: "think more"}, protocol.TextDeltaEvent{Text: "界 e\u0301"},
		protocol.NoticeEvent{Message: "note"},
		protocol.TextDeltaEvent{Text: "after"}, protocol.ResponseDiscardedEvent{TextBytes: 5},
		protocol.TextDeltaEvent{Text: "retry"}, protocol.TurnFinishedEvent{Status: "completed"},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %#v", got)
	}
}

// A large backlog stays in bounded frames, and a closed channel ends the merge.
func TestMergeDeltasIsBounded(t *testing.T) {
	events := make(chan agent.Event, 64)
	for range 64 {
		events <- protocol.TextDeltaEvent{Text: strings.Repeat("x", 4096)}
	}
	close(events)
	total := 0
	for event := range events {
		merged, next := mergeDeltas(event, events)
		text := merged.(protocol.TextDeltaEvent).Text
		if next != nil || len(text) > maxMergedDelta+4096 {
			t.Fatal(len(text), next)
		}
		total += len(text)
	}
	if total != 64*4096 {
		t.Fatal(total)
	}
}
