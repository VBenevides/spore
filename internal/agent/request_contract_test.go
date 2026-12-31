package agent

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"reflect"
	"strings"
	"testing"
	"testing/synctest"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type diagnosticTool struct {
	testTool
	description string
}

func (d *diagnosticTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "read", Description: d.description,
		Parameters: jsontext.Value(`{"type":"object","properties":{"path":{"type":"string"}}}`)}
}

type diagnosticProvider struct {
	*models.Scripted
	requests []models.Request
	retry    bool
}

func (p *diagnosticProvider) Stream(_ context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	data, err := json.Marshal(request)
	if err != nil {
		return models.Reply{}, err
	}
	var saved models.Request
	if err := json.Unmarshal(data, &saved); err != nil {
		return models.Reply{}, err
	}
	p.requests = append(p.requests, saved)
	if p.retry && len(p.requests) == 1 {
		return models.Reply{}, &models.Error{Kind: models.IncompleteToolCall}
	}
	return models.Reply{Text: "done", StopReason: "stop", Usage: models.Usage{
		InputTokens: 7, CacheReadTokens: 3, CacheWriteTokens: 2, OutputTokens: 99,
	}}, nil
}

func diagnosticCapture(t *testing.T, enabled, retry bool, description string) ([]protocol.RequestCompositionEvent, protocol.RequestStartedEvent, []models.Request) {
	t.Helper()
	tool := &diagnosticTool{description: description}
	h := newHarness(t, nil, tool)
	provider := &diagnosticProvider{Scripted: models.NewScripted(nil), retry: retry}
	h.agent.provider = provider
	h.agent.SetRequestDiagnostics(enabled)
	profile, backend := "minimal", "spore-slim"
	h.agent.SetRequestProfile(&profile, &backend)
	h.turn.System, h.turn.Prompt = "system-secret", "prompt-secret"
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	var metadata []protocol.RequestCompositionEvent
	var started protocol.RequestStartedEvent
	for _, event := range h.events {
		switch event := event.(type) {
		case protocol.RequestCompositionEvent:
			metadata = append(metadata, event)
		case protocol.RequestStartedEvent:
			started = event
		}
	}
	return metadata, started, provider.requests
}

func TestRequestDiagnosticsPreservePayloadsAndPrivacy(t *testing.T) {
	enabled, _, requests := diagnosticCapture(t, true, false, "schema-secret")
	disabled, _, without := diagnosticCapture(t, false, false, "schema-secret")
	if len(disabled) != 0 || !reflect.DeepEqual(requests, without) || len(enabled) != 1 || len(requests) != 1 {
		t.Fatal("diagnostics changed requests", len(enabled), len(disabled))
	}
	if requests[0].Tools[0].Name != "read" || enabled[0].InputTokens == nil || *enabled[0].InputTokens != 12 {
		t.Error("tool or input usage differs", enabled)
	}
	sizes, ok := requests[0].CompositionChars()
	if !ok || !reflect.DeepEqual(sizes, enabled[0].Sizes) {
		t.Error(sizes, enabled[0].Sizes)
	}
	data, err := protocol.Encode(enabled[0])
	if err != nil {
		t.Fatal(err)
	}
	var wire map[string]jsontext.Value
	// Go keeps the event discriminator in the enclosing notification.
	if err := json.Unmarshal(data, &wire); err != nil || len(wire) != 5 || enabled[0].EventName() != "request_composition" {
		t.Fatal("diagnostic wire fields differ", string(data), err)
	}
	for _, secret := range []string{"system-secret", "prompt-secret", "schema-secret"} {
		if strings.Contains(string(data), secret) {
			t.Error("diagnostic contains raw content", secret)
		}
	}
	var numeric map[string]uint64
	if err := json.Unmarshal(wire["sizes"], &numeric); err != nil || len(numeric) != len(sizes) {
		t.Fatal("sizes are not unsigned counts", err)
	}
}

func TestRequestRepairRetainsIdentityAndUpdatesSizes(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		metadata, _, requests := diagnosticCapture(t, true, true, "schema-secret")
		if len(metadata) != 2 || len(requests) != 2 {
			t.Fatal(len(metadata), len(requests))
		}
		if metadata[0].RequestID != metadata[1].RequestID || metadata[0].Attempt != 1 || metadata[1].Attempt != 2 ||
			metadata[0].InputTokens != nil || metadata[1].InputTokens == nil || *metadata[1].InputTokens != 12 {
			t.Error(metadata)
		}
		for i, request := range requests {
			sizes, ok := request.CompositionChars()
			if !ok || !reflect.DeepEqual(sizes, metadata[i].Sizes) {
				t.Error(i, sizes, metadata[i].Sizes)
			}
		}
		if reflect.DeepEqual(metadata[0].Sizes, metadata[1].Sizes) {
			t.Error("repair did not change measured source sizes")
		}
	})
}

func TestCompositionCountsUnicodeAndSourceRoles(t *testing.T) {
	request := models.Request{MaxOutputTokens: 1}
	sizes, ok := request.CompositionChars()
	if !ok {
		t.Fatal("empty request counts failed")
	}
	for _, value := range sizes {
		if value != 0 {
			t.Error("nonzero empty count", sizes)
		}
	}
	request.System = "β🦀"
	request.Messages = []models.Message{models.ToolMessage("id", "file-secret", false), models.UserMessage("user-secret")}
	request.Tools = []models.ToolDefinition{(&diagnosticTool{description: "schema-secret"}).Definition()}
	sizes, ok = request.CompositionChars()
	if !ok || sizes["system_prompt_chars"] != 2 {
		t.Fatal(sizes)
	}
	for key, value := range map[string]any{
		"tool_definition_chars": request.Tools[0], "tool_result_chars": request.Messages[0], "other_context_chars": request.Messages[1],
	} {
		data, err := json.Marshal(value, json.Deterministic(true))
		if err != nil || sizes[key] != uint64(len([]rune(string(data)))) {
			t.Error(key, sizes[key], string(data), err)
		}
	}
}

func TestRequestProvenanceHidesPromptAndSchema(t *testing.T) {
	_, first, _ := diagnosticCapture(t, true, false, "schema-secret-one")
	_, second, _ := diagnosticCapture(t, true, false, "schema-secret-two")
	_, disabled, _ := diagnosticCapture(t, false, false, "schema-secret-one")
	if !reflect.DeepEqual(first, disabled) || first.Profile == nil || *first.Profile != "minimal" ||
		first.AgentBackend == nil || *first.AgentBackend != "spore-slim" || first.Purpose != "main" {
		t.Error(first, disabled)
	}
	if first.PromptSHA256 == nil || first.ToolSchemaSHA256 == nil || second.PromptSHA256 == nil || second.ToolSchemaSHA256 == nil {
		t.Fatal("request provenance is missing")
	}
	for _, hash := range []string{*first.PromptSHA256, *first.ToolSchemaSHA256} {
		if len(hash) != 64 || strings.IndexFunc(hash, func(r rune) bool { return !strings.ContainsRune("0123456789abcdefABCDEF", r) }) >= 0 {
			t.Error("invalid digest format", hash)
		}
	}
	if *first.PromptSHA256 != *second.PromptSHA256 || *first.ToolSchemaSHA256 == *second.ToolSchemaSHA256 {
		t.Error("provenance did not track the advertised schema")
	}
	for _, event := range []protocol.RequestStartedEvent{first, second} {
		data, err := protocol.Encode(event)
		if err != nil {
			t.Fatal(err)
		}
		for _, secret := range []string{"system-secret", "prompt-secret", "schema-secret"} {
			if strings.Contains(string(data), secret) {
				t.Error("raw provenance content", secret)
			}
		}
	}
}
