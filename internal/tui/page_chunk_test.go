package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
)

func TestPageChunkValidation(t *testing.T) {
	valid := jsontext.Value(`{"index":2,"offset":0,"text":"readable","total":9007199254740993,"prompt_id":18446744073709551615,"next_offset":32,"favorite":true,"detached":false,"archived":null,"blocks":[{"kind":"assistant","text":"answer","images":["workspace.png","spore-session://pic"]}]}`)
	page, e := DecodePageChunk(valid)
	if e != nil {
		t.Fatal(e)
	}
	if page.Index != 2 || page.Total == nil || *page.Total != 9007199254740993 || page.PromptID == nil || *page.PromptID != 18446744073709551615 || page.Archived != nil || !page.Favorite || len(page.Sections) != 1 || len(page.Sections[0].Images) != 2 {
		t.Fatal(page)
	}
	for _, raw := range []string{`{}`, `{"index":null,"offset":0,"text":"x"}`, `{"index":-1,"offset":0,"text":"x"}`, `{"index":1.1,"offset":0,"text":"x"}`, `{"index":0,"offset":null,"text":"x"}`, `{"index":0,"offset":0,"text":null}`, `{"index":0,"offset":0,"text":"x","blocks":{}}`, `{"index":0,"offset":0,"text":"x","blocks":[{"kind":"unknown","text":"x"}]}`, `{"index":0,"offset":0,"text":"x","blocks":[{"kind":"tool","text":"x","images":null}]}`, `{"index":0,"offset":0,"text":"x","blocks":[{"kind":"tool","text":"x","images":["../secret"]}]}`, `{"index":0,"offset":0,"text":"x","blocks":[{"kind":"tool","text":"x","images":["/secret"]}]}`} {
		if _, e := DecodePageChunk(jsontext.Value(raw)); e == nil {
			t.Fatal(raw)
		}
	}
	for _, field := range []string{"text", "blocks"} {
		object := map[string]any{"index": 0, "offset": 0, "text": "ok"}
		if field == "text" {
			object[field] = strings.Repeat("猫", maxPageRunes+len("x"))
		} else {
			object[field] = []Section{{Kind: "tool", Text: strings.Repeat("猫", maxPageRunes+len("x"))}}
		}
		raw, e := json.Marshal(object)
		if e != nil {
			t.Fatal(e)
		}
		if _, e = DecodePageChunk(raw); e == nil {
			t.Fatal("oversized", field)
		}
	}
	object := map[string]any{"index": 0, "offset": 0, "text": "ok", "blocks": make([]Section, 129)}
	raw, _ := json.Marshal(object)
	if _, e = DecodePageChunk(raw); e == nil {
		t.Fatal("too many sections")
	}
	for _, kind := range []string{"tool", "error", "skill", "thinking"} {
		if !(Section{Kind: kind}).Collapsible() {
			t.Fatal(kind)
		}
	}
	if (Section{Kind: "assistant"}).Collapsible() {
		t.Fatal("answer unexpectedly collapsed")
	}
}
func FuzzPageChunk(f *testing.F) {
	f.Add(`{"index":0,"offset":0,"text":"hello"}`)
	f.Add(`{"index":0,"offset":0,"text":"hello","blocks":null}`)
	f.Fuzz(func(t *testing.T, raw string) {
		if len(raw) > 65536 {
			return
		}
		page, e := DecodePageChunk(jsontext.Value(raw))
		if e != nil {
			return
		}
		if len(page.Sections) > 128 {
			t.Fatal("section bound")
		}
		for _, section := range page.Sections {
			for _, image := range section.Images {
				if !safeSnapshotImage(image) {
					t.Fatal("unsafe image accepted")
				}
			}
		}
	})
}
