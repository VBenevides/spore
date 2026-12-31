package protocol

import (
	"strings"
	"testing"
)

func TestUnfinishedTranscriptCachesOneImmutableView(t *testing.T) {
	var transcript Transcript
	original := strings.Repeat("界 👩‍💻 e\u0301\n", 10000)
	transcript.Delta("turn", original)
	first, ok := transcript.Text("turn")
	if !ok || first != original {
		t.Fatal("missing text")
	}
	if allocations := testing.AllocsPerRun(50, func() { transcript.Text("turn") }); allocations != 0 {
		t.Fatal("unchanged draft allocates", allocations)
	}
	transcript.Delta("turn", "")
	transcript.Discard("turn", 0)
	if transcript.turns["turn"].display != first {
		t.Fatal("no-op update invalidated view")
	}
	transcript.Discard("turn", uint(len(original)))
	transcript.Delta("turn", strings.Repeat("x", len(original)))
	second, _ := transcript.Text("turn")
	if second == first || len(second) != len(first) || first != original {
		t.Fatal("view stayed stale or old string changed")
	}
	transcript.Finish("turn", "done")
	if text, _ := transcript.Text("turn"); text != "done" || len(transcript.turns["turn"].text) != 0 {
		t.Fatal("finish retained draft")
	}
}
