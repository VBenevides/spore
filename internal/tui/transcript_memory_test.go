package tui

import (
	"strings"
	"testing"
	"unsafe"
)

func TestReasoningDiscardDetachesSmallPrefixes(t *testing.T) {
	turn := "turn"
	original := "界 kept" + strings.Repeat("x", 2*1024*1024)
	view := TranscriptView{Entries: []Entry{{Role: "thinking", Text: original, Turn: &turn}}}
	view.Discard(turn, 0, 2*1024*1024)
	if len(view.Entries) != 1 || view.Entries[0].Text != "界 kept" {
		t.Fatal("reasoning text changed")
	}
	if unsafe.StringData(view.Entries[0].Text) == unsafe.StringData(original) {
		t.Fatal("small prefix retains large reasoning string")
	}
	view.Discard(turn, 0, uint(len(view.Entries[0].Text)))
	if len(view.Entries) != 0 {
		t.Fatal("empty reasoning survived")
	}
}
