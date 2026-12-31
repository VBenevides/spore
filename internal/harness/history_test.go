package harness

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
)

func TestHistoryRenderAndChunks(t *testing.T) {
	records := []jsontext.Value{
		jsontext.Value(`{"type":"user","message":{"role":"user","text":"<skill name=\"go\" location=\"x\">\nbody\n</skill>\nlook","images":[{"source":"a.png"},{"source":"/etc/x.png"},{"source":"../y.png"}]}}`),
		jsontext.Value(`{"type":"assistant","message":{"role":"assistant","text":"ok","tool_calls":[{"id":"c","name":"bash","arguments":{"command":"ls"}}]}}`),
		jsontext.Value(`{"type":"tool_intent","id":"c","name":"bash"}`),
		jsontext.Value(`{"type":"tool_outcome","id":"c","message":{"role":"tool","text":"boom","is_error":true}}`),
		jsontext.Value(`{"type":"reasoning","text":"think"}`),
	}
	pieces := renderPage(records, 1, PageTimer{})
	window, err := chunkPieces(pieces, 0, false)
	if err != nil {
		t.Fatal(err)
	}
	var got []string
	for _, block := range window.blocks {
		got = append(got, block["kind"].(string)+"="+strings.TrimSpace(block["text"].(string)))
		if block["kind"] == "user" && len(block["images"].([]string)) != 1 {
			t.Fatalf("images %v", block["images"])
		}
	}
	want := []string{"skill=SKILL go\nbody", "user=look", "assistant=ok", "error=bash $ ls · failed\noutput: boom", "thinking=think"}
	if strings.Join(got, "|") != strings.Join(want, "|") {
		t.Fatalf("blocks %q", got)
	}

	long := []piece{textPiece("ASSISTANT", strings.Repeat("é", pageChunkChars+100))}
	first, err := chunkPieces(long, 0, false)
	if err != nil || !first.more || first.count != pageChunkChars {
		t.Fatalf("first chunk %v %v", first.count, err)
	}
	last, err := chunkPieces(long, 0, true)
	if err != nil || last.more || last.count != pageChunkChars {
		t.Fatalf("tail chunk %v %v", last.count, err)
	}
	if _, err := chunkPieces(long, 1<<20, false); err == nil {
		t.Fatal("accepted an offset beyond the page")
	}
}
