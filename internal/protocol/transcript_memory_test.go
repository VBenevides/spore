package protocol

import (
	"strings"
	"testing"
	"unicode/utf8"
)

func TestFinishedTranscriptSharesImmutableText(t *testing.T) {
	var transcript Transcript
	text := strings.Repeat("界 e\u0301 👩‍💻\n", 10000)
	transcript.Finish("turn", text)
	if len(transcript.turns["turn"].text) != 0 {
		t.Fatal("finished transcript retains another byte buffer")
	}
	if got, ok := transcript.Text("turn"); !ok || got != text {
		t.Fatal("final text changed")
	}
	if allocations := testing.AllocsPerRun(50, func() { transcript.Finish("turn", text); transcript.Text("turn") }); allocations != 0 {
		t.Fatal("finished text lookup or replacement allocates", allocations)
	}
	transcript.Delta("turn", "ignored")
	transcript.Discard("turn", uint(len(text)))
	if got, _ := transcript.Text("turn"); got != text {
		t.Fatal("closed turn changed")
	}
	transcript.Finish("turn", "replacement")
	if got, _ := transcript.Text("turn"); got != "replacement" {
		t.Fatal(got)
	}
}

func TestTranscriptDiscardReleasesOversizedBackingBuffers(t *testing.T) {
	var transcript Transcript
	original := "界" + strings.Repeat("x", 2*1024*1024)
	transcript.Delta("turn", original)
	transcript.Discard("turn", uint(len(original)-2))
	if text, _ := transcript.Text("turn"); text != "" || !utf8.ValidString(text) {
		t.Fatal("partial rune survived", text)
	}
	if cap(transcript.turns["turn"].text) != 0 {
		t.Fatal("empty transcript retains its old backing buffer")
	}
	transcript.Delta("turn", "prefix"+strings.Repeat("x", 2*1024*1024))
	transcript.Discard("turn", 2*1024*1024)
	if text, _ := transcript.Text("turn"); text != "prefix" {
		t.Fatal(text)
	}
	if cap(transcript.turns["turn"].text) > 64*1024 {
		t.Fatal("small prefix retains oversized backing buffer")
	}
	transcript.Delta("turn", " suffix")
	if text, _ := transcript.Text("turn"); text != "prefix suffix" {
		t.Fatal(text)
	}
}
