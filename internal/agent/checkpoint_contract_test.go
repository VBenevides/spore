package agent

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestIndependentSourcesInheritWithoutOrderDependence(t *testing.T) {
	regular, slim := SourceRegular, SourceSlim
	composition := Composition{SystemPrompt: &regular}
	composition.Preset = slim
	for _, part := range Parts {
		want := slim
		if part == "system_prompt" || part == "tool_output" {
			want = regular
		}
		if composition.Source(part) != want {
			t.Error(part, composition.Source(part))
		}
	}
	composition.Tools = &regular
	if composition.Source("tool_schemas") != regular || composition.Source("tool_output") != regular {
		t.Error("tool components did not inherit")
	}
	composition.ToolOutput = &slim
	if composition.Source("tool_output") != slim || composition.Source("tool_schemas") != regular {
		t.Error("explicit output override changed schema")
	}
}

func TestLegacyProjectionLabelsDoNotRewriteOtherData(t *testing.T) {
	var composition map[string]any
	if err := json.Unmarshal((Composition{Preset: SourceSlim}).Resolved("fixture"), &composition); err != nil {
		t.Fatal(err)
	}
	current := map[string]any{"composition": composition, "system": "Literal pi-rewrite text", "tools": []any{}, "model": "fixture"}
	identity := mustEncode(current)
	var legacy map[string]any
	if err := json.Unmarshal(identity, &legacy); err != nil {
		t.Fatal(err)
	}
	legacyComposition := legacy["composition"].(map[string]any)
	legacyComposition["preset"] = "pi-rewrite"
	for _, part := range Parts {
		legacyComposition[part] = "pi-native"
	}
	legacyComposition["tool_output"] = "spore-native"
	history := []models.Message{models.UserMessage("Literal spore-native text")}
	record, err := sessionCheckpoint(jsontext.Value(`{"header":{"type":"session"},"entries":[{"type":"compaction"}]}`), history, mustEncode(legacy))
	if err != nil {
		t.Fatal(err)
	}
	before := string(record)
	entries, count := sessionState([]jsontext.Value{record}, history, identity)
	if len(entries) != 2 || count != 1 || string(record) != before || history[0].Text != "Literal spore-native text" {
		t.Fatal("legacy projection failed or changed literal data", entries, count)
	}
	composition["tools"] = "spore-regular"
	if entries, count := sessionState([]jsontext.Value{record}, history, mustEncode(current)); len(entries) != 0 || count != 0 {
		t.Error("changed tool composition reused projection", entries, count)
	}
	composition["tools"] = string(SourceSlim)
	current["system"], current["tools"] = "Literal spore-slim text", []any{map[string]any{"name": "new"}}
	composition["spore_version"] = "999.0.0"
	if _, count := sessionState([]jsontext.Value{record}, history, mustEncode(current)); count != 1 {
		t.Error("prompt, schema, or version change discarded projection")
	}
}

func TestSessionStateKeepsOnlyLatestProjection(t *testing.T) {
	identity := jsontext.Value(`{"context":"spore-slim"}`)
	history := []models.Message{models.UserMessage("old"), models.AssistantText("old answer"), models.UserMessage("new")}
	first, err := sessionCheckpoint(jsontext.Value(`{"header":{"type":"session"},"entries":[{"type":"compaction","marker":"old"}]}`), history[:2], identity)
	if err != nil {
		t.Fatal(err)
	}
	second, err := sessionCheckpoint(jsontext.Value(`{"entries":[{"type":"compaction","marker":"new"}]}`), history, identity)
	if err != nil {
		t.Fatal(err)
	}
	entries, count := sessionState([]jsontext.Value{first, second}, history, identity)
	if count != len(history) || len(entries) != 2 || RecordKind(entries[0]) != "session" {
		t.Fatal(count, entries)
	}
	if !strings.Contains(string(entries[1]), `"marker":"new"`) || strings.Contains(string(mustEncode(entries)), `"marker":"old"`) {
		t.Error("old projection survived", entries)
	}
}

func TestCheckpointSurvivesModelAndBudgetChanges(t *testing.T) {
	stored := jsontext.Value(`{"system":"prompt","tools":[],"model":"old","context_window":1000000,"output_tokens":128000,"retries":2}`)
	current := jsontext.Value(`{"system":"prompt","tools":[],"model":"new","context_window":500000,"output_tokens":64000,"retries":0}`)
	history := []models.Message{models.UserMessage("original")}
	record, err := sessionCheckpoint(jsontext.Value(`{"header":{"type":"session"},"entries":[{"type":"compaction"}]}`), history, stored)
	if err != nil {
		t.Fatal(err)
	}
	if entries, count := sessionState([]jsontext.Value{record}, history, current); len(entries) != 2 || count != 1 {
		t.Error(entries, count)
	}
	for _, data := range []string{`null`, `{}`, `{"entries":false}`, `{"entries":[],"header":null}`} {
		if _, err := sessionCheckpoint(jsontext.Value(data), history, current); err == nil {
			t.Error("bad checkpoint accepted", data)
		}
	}
	if _, err := sessionCheckpoint(jsontext.Value(`{"entries":[]}`), history, current); err != nil {
		t.Error("empty projection rejected", err)
	}
}

func TestDefaultCompositionAndInvalidSourcesFailClosed(t *testing.T) {
	composition := Composition{}
	if composition.UsesSlim() {
		t.Fatal("default composition uses slim")
	}
	for _, part := range Parts {
		if composition.Source(part) != SourceRegular {
			t.Error("default source differs", part)
		}
	}
	if _, err := ParseSource("none"); err == nil {
		t.Error("unknown source accepted")
	}
	for _, input := range []string{`null`, `{"preset":false}`, `{"tools":""}`, `{"unknown":0}`} {
		if protocol.Decode([]byte(input), &Composition{}) == nil {
			t.Error("invalid composition decoded", input)
		}
	}
	for _, err := range []error{&models.Error{Kind: models.IncompleteToolCall}, &models.Error{Kind: models.Quota}, models.ErrCancelled} {
		if sessionError(err) != "" {
			t.Error("private model failure escaped", err)
		}
	}
}
