package tui

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math/rand/v2"
	"os"
	"os/exec"
	"reflect"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestTranscriptRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_TRANSCRIPT_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_TRANSCRIPT_HELPER for original Rust transcript oracle")
	}
	type wireEntry struct {
		Role   string   `json:"role"`
		Text   string   `json:"text"`
		Turn   *string  `json:"turn"`
		ToolID *string  `json:"tool_id"`
		Images []string `json:"images"`
	}
	view := func(v *TranscriptView) []wireEntry {
		entries := make([]wireEntry, 0, len(v.Entries))
		for _, entry := range v.Entries {
			var tool *string
			if entry.ToolID != "" {
				id := entry.ToolID
				tool = &id
			}
			images := entry.Images
			if images == nil {
				images = []string{}
			}
			entries = append(entries, wireEntry{entry.Role, v.EntryText(entry), entry.Turn, tool, images})
		}
		return entries
	}
	rng := rand.New(rand.NewPCG(42, 256))
	texts := []string{"a", "中🐈", "é", `{"kind":"skill","name":"s","text":"body"}`, "reason\nnext", "\x1b[31m"}
	names := []string{"bash", "read", "resources", "delegate", "write", "edit"}
	var input bytes.Buffer
	expected := [][][]wireEntry{}
	for range 100 {
		var v TranscriptView
		v.Submitted("question", nil)
		turn := "primary"
		events := []protocol.Event{}
		views := [][]wireEntry{}
		emit := func(kind protocol.EventKind) {
			v.Apply(turn, kind)
			events = append(events, protocol.Event{Sequence: uint64(len(events) + 1), TurnID: &turn, Kind: kind})
			views = append(views, view(&v))
		}
		emit(protocol.TurnStartedEvent{})
		for i := range 16 {
			text := texts[rng.IntN(len(texts))]
			id := fmt.Sprint(i)
			name := names[rng.IntN(len(names))]
			switch i % 6 {
			case 0:
				emit(protocol.ReasoningDeltaEvent{Text: text})
			case 1:
				emit(protocol.ToolStartedEvent{ID: id, Name: name, Arguments: jsontext.Value(`{"path":"example.txt","content":"abc","command":"pwd"}`)})
				emit(protocol.ToolFinishedEvent{ID: id, Output: text, IsError: rng.IntN(4) == 0})
			case 2:
				emit(protocol.TextDeltaEvent{Text: text})
			case 3:
				emit(protocol.ResponseDiscardedEvent{TextBytes: uint(rng.IntN(8)), ReasoningBytes: uint(rng.IntN(8))})
			case 4:
				emit(protocol.SkillEvent{Name: "s", Content: text})
			case 5:
				emit(protocol.ToolFinishedEvent{ID: "missing", Output: text})
			}
		}
		status := "completed"
		if rng.IntN(2) == 0 {
			status = "failed"
		}
		emit(protocol.TurnFinishedEvent{Text: texts[rng.IntN(len(texts))], Status: status})
		raw, err := json.Marshal(map[string]any{"prompt": "question", "events": events})
		if err != nil {
			t.Fatal(err)
		}
		input.Write(raw)
		input.WriteByte('\n')
		expected = append(expected, views)
	}
	snapshots := []jsontext.Value{jsontext.Value(`{"messages":[]}`), jsontext.Value(`{"session":"s","messages":[{"role":"user","text":"<skill name=\"s\">\nbody\n</skill>\nask","images":["../bad","safe.png"]},{"role":"tool","text":"failed","is_error":true}]}`), jsontext.Value(`{"messages":[{"role":"user","skills":[{"name":"s","text":"explicit"}],"text":"ask"}]}`)}
	for _, snapshot := range snapshots {
		v := TranscriptView{Entries: SnapshotEntries(snapshot)}
		expected = append(expected, [][]wireEntry{view(&v)})
		raw, err := json.Marshal(map[string]jsontext.Value{"snapshot": snapshot})
		if err != nil {
			t.Fatal(err)
		}
		input.Write(raw)
		input.WriteByte('\n')
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper)
	cmd.Stdin = &input
	output, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	scanner := bufio.NewScanner(bytes.NewReader(output))
	scanner.Buffer(make([]byte, 4096), 8<<20)
	i := 0
	for scanner.Scan() {
		if i >= len(expected) {
			t.Fatal("extra output")
		}
		var got [][]wireEntry
		if err := json.Unmarshal(scanner.Bytes(), &got); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(got, expected[i]) {
			for step := range got {
				if step >= len(expected[i]) || !reflect.DeepEqual(got[step], expected[i][step]) {
					t.Fatalf("case %d step %d\nRust=%+v\nGo=%+v", i, step, got[step], expected[i][step])
				}
			}
			t.Fatal("view count mismatch")
		}
		i++
	}
	if scanner.Err() != nil || i != len(expected) {
		t.Fatal(i, scanner.Err())
	}
}
