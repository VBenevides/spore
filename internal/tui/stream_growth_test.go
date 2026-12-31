package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

// Reasoning entries and detached streams grow in place, and a discard between
// deltas removes the same bytes as before.
func TestStreamedTextAfterDiscard(t *testing.T) {
	var view TranscriptView
	view.Apply("t", protocol.TurnStartedEvent{})
	pager := Pager{Live: &DetachedStream{Turn: "t"}}
	for range 100 {
		view.Apply("t", protocol.ReasoningDeltaEvent{Text: "界 "})
		pager.StreamDelta("t", "界 ", true)
		pager.StreamDelta("t", "ab", false)
	}
	view.Apply("t", protocol.ResponseDiscardedEvent{ReasoningBytes: 8})
	pager.DiscardStream("t", 3, 8)
	view.Apply("t", protocol.ReasoningDeltaEvent{Text: "end"})
	pager.StreamDelta("t", "end", true)
	pager.StreamDelta("t", "end", false)
	want := strings.Repeat("界 ", 98) + "end"
	if got := view.Entries[len(view.Entries)-1]; got.Role != "thinking" || got.Text != want {
		t.Fatalf("entry %q %q", got.Role, got.Text)
	}
	if pager.Live.Reasoning != want || pager.Live.Text != strings.Repeat("ab", 98)+"a"+"end" {
		t.Fatalf("stream %q %q", pager.Live.Reasoning, pager.Live.Text)
	}
}
