package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestTranscriptPhasesAndDiscard(t *testing.T) {
	var v TranscriptView
	v.Submitted("prompt", []string{"pic.png"})
	v.Apply("a", protocol.TurnStartedEvent{})
	v.Apply("a", protocol.ReasoningDeltaEvent{Text: "before🐈"})
	v.Apply("a", protocol.TextDeltaEvent{Text: "draft🐈"})
	v.Apply("a", protocol.ToolStartedEvent{ID: "x", Name: "bash", Arguments: jsontext.Value(`{"command":"pwd"}`)})
	v.Apply("a", protocol.ReasoningDeltaEvent{Text: "after🐈"})
	if v.Entries[len(v.Entries)-1].Text != "after🐈" {
		t.Fatal(v.Entries)
	}
	v.Discard("a", 1, 1)
	for _, entry := range v.Entries {
		if !utf8.ValidString(entry.Text) {
			t.Fatal("split UTF-8")
		}
	}
	if text, _ := v.Transcript.Text("a"); text != "draft" {
		t.Fatal(text)
	}
	v.Apply("a", protocol.TextDeltaEvent{Text: " corrected"})
	if v.Entries[len(v.Entries)-1].Role != "assistant" {
		t.Fatal("answer not below tools")
	}
	v.Apply("a", protocol.TurnFinishedEvent{Text: "answer", Status: "completed"})
	if v.EntryText(v.Entries[len(v.Entries)-1]) != "answer" {
		t.Fatal("final draft not replaced")
	}
	v.Submitted("next", nil)
	if len(v.Entries) != 1 || len(v.tools) != 0 {
		t.Fatal("old interaction retained")
	}
	v.Apply("b", protocol.TurnStartedEvent{})
	v.Apply("b", protocol.TurnFinishedEvent{Status: "failed"})
	last := v.Entries[len(v.Entries)-1]
	if last.Role != "error" || !strings.Contains(v.EntryText(last), "without a diagnostic") {
		t.Fatal(last)
	}
	v.Apply("b", protocol.PromptWithdrawnEvent{})
	if len(v.Entries) != 0 {
		t.Fatal(v.Entries)
	}
}
func TestTranscriptToolsAndSkills(t *testing.T) {
	skill := `{"kind":"skill","name":"example","text":"body","invocation":"manual","authority":"not display"}`
	for _, name := range []string{"discover_resources", "resources", "bash"} {
		var v TranscriptView
		v.Apply("a", protocol.ToolStartedEvent{ID: "t", Name: name, Arguments: jsontext.Value(`{}`)})
		v.Apply("a", protocol.ToolFinishedEvent{ID: "t", Output: skill})
		entry := v.Entries[0]
		if name == "resources" || name == "discover_resources" {
			if entry.Role != "skill" || entry.Text != "example\nbody" {
				t.Fatal(entry)
			}
		} else if entry.Role == "skill" {
			t.Fatal("ordinary tool spoofed skill")
		}
	}
	for _, raw := range []string{`{"kind":"skill","name":"x","text":"y","invocation":null}`, `{"kind":"file","name":"x","text":"y"}`, `{"kind":"skill","name":"x","text":""}`, strings.Repeat("x", 24001)} {
		if _, ok := loadedSkill(raw); ok {
			t.Fatal(raw)
		}
	}
	var v TranscriptView
	v.Apply("a", protocol.ToolFinishedEvent{ID: "untracked", Output: skill})
	if len(v.Entries) != 1 || v.Entries[0].Role != "skill" {
		t.Fatal(v.Entries)
	}
	v.Submitted("", nil)
	for i := 0; i < 1000; i++ {
		v.Apply("a", protocol.ToolStartedEvent{ID: fmt.Sprint(i), Name: "bash"})
	}
	if len(v.tools) != 128 {
		t.Fatal(len(v.tools))
	}
	v.Apply("a", protocol.ToolStartedEvent{ID: "err", Name: "exec"})
	v.Apply("a", protocol.ToolFinishedEvent{ID: "err", Output: "failed", IsError: true})
	entry := v.Entries[len(v.Entries)-1]
	if entry.Role != "exec" || !strings.Contains(entry.Text, "failed") {
		t.Fatal(entry)
	}
}
func TestTranscriptSnapshot(t *testing.T) {
	raw := jsontext.Value(`{"messages":[{"role":"user","text":"<skill name=\"safe\">\nbody\n</skill>\nquestion","images":["../secret","/absolute","safe.png","spore-session://pic"]},{"role":"tool","text":"failure","is_error":true},{"role":"user","text":"explicit question","skills":[{"name":"x","text":"verified"}]}]}`)
	entries := SnapshotEntries(raw)
	if len(entries) != 5 || entries[0].Role != "skill" || entries[0].Text != "safe\nbody" || entries[1].Text != "question" || len(entries[1].Images) != 2 || entries[2].Role != "error" || entries[3].Text != "x\nverified" {
		t.Fatal(entries)
	}
	text := "<skill name=\"safe\">\nunterminated"
	skills, remainder := skillEnvelopes(text)
	if len(skills) != 0 || remainder != text {
		t.Fatal(skills, remainder)
	}
	// The snapshot parser stores display data only, without emitting control bytes.
	// Sanitization still belongs to the actual render boundary, not model text.
	if len(SnapshotEntries(jsontext.Value(`{"messages":null}`))) != 0 {
		t.Fatal("null messages")
	}
	var v TranscriptView
	v.Submitted("user", nil)
	v.Apply("", protocol.TurnStartedEvent{})
	v.Apply("", protocol.TextDeltaEvent{Text: "empty-id stream"})
	if v.EntryText(v.Entries[0]) != "user" || v.EntryText(v.Entries[1]) != "empty-id stream" {
		t.Fatal("absent turn confused with empty turn")
	}
}
func FuzzTranscriptDiscard(f *testing.F) {
	f.Add("猫🐈", "thinking👩‍💻", uint(1))
	f.Fuzz(func(t *testing.T, text, thinking string, count uint) {
		if len(text)+len(thinking) > 16384 || !utf8.ValidString(text) || !utf8.ValidString(thinking) {
			return
		}
		var v TranscriptView
		v.Apply("t", protocol.TurnStartedEvent{})
		v.Apply("t", protocol.TextDeltaEvent{Text: text})
		v.Apply("t", protocol.ReasoningDeltaEvent{Text: thinking})
		v.Discard("t", count, count)
		for _, entry := range v.Entries {
			if !utf8.ValidString(v.EntryText(entry)) {
				t.Fatal("invalid UTF-8 discard")
			}
		}
	})
}
