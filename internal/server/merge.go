package server

import (
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/protocol"
)

// maxMergedDelta keeps one merged frame small.
const maxMergedDelta = 32 * 1024

// mergeDeltas joins the text or reasoning deltas that already wait in events,
// so that a fast reply needs fewer frames. It never waits for more input. next
// is a waiting event of another kind that the caller must handle after merged.
func mergeDeltas(event agent.Event, events <-chan agent.Event) (merged, next agent.Event) {
	first, reasoning, ok := deltaText(event)
	if !ok {
		return event, nil
	}
	var text strings.Builder
	text.WriteString(first)
	for text.Len() < maxMergedDelta && next == nil {
		select {
		case following, open := <-events:
			if !open {
				return mergedDelta(text.String(), reasoning), nil
			}
			if more, kind, ok := deltaText(following); ok && kind == reasoning {
				text.WriteString(more)
			} else {
				next = following
			}
		default:
			return mergedDelta(text.String(), reasoning), nil
		}
	}
	return mergedDelta(text.String(), reasoning), next
}

func deltaText(event agent.Event) (text string, reasoning, ok bool) {
	switch delta := event.(type) {
	case protocol.TextDeltaEvent:
		return delta.Text, false, true
	case protocol.ReasoningDeltaEvent:
		return delta.Text, true, true
	}
	return "", false, false
}

func mergedDelta(text string, reasoning bool) agent.Event {
	if reasoning {
		return protocol.ReasoningDeltaEvent{Text: text}
	}
	return protocol.TextDeltaEvent{Text: text}
}
