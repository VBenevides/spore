// The component composition selects the regular or the slim implementation of
// each part. It never selects permissions.

package agent

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"math"
	"slices"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// PiVersion is the pinned version of the slim contract.
const PiVersion = "1.10.0"

// Source is the implementation of one part.
type Source string

// Sources. The empty source means that the preset applies.
const (
	SourceRegular Source = "spore-regular"
	SourceSlim    Source = "spore-slim"
)

// ParseSource reads a source name and its old names.
func ParseSource(value string) (Source, error) {
	switch value {
	case "spore-regular", "spore-native":
		return SourceRegular, nil
	case "spore-slim", "pi-rewrite", "pi-native":
		return SourceSlim, nil
	}
	return "", errors.New("component source must be spore-regular or spore-slim (legacy aliases: spore-native, pi-rewrite, pi-native)")
}

// UnmarshalText reads a source.
func (s *Source) UnmarshalText(text []byte) error {
	source, err := ParseSource(string(text))
	*s = source
	return err
}

// Parts are the names of the components.
var Parts = []string{
	"system_prompt", "instructions", "tools", "tool_schemas", "tool_output",
	"agent_loop", "context", "transport",
}

// Composition selects each component. Unset output uses regular formatting.
// Other unset components inherit the preset. The zero value is all regular.
type Composition struct {
	protocol.Closed
	Preset       Source  `json:"preset" wire:"default"`
	SystemPrompt *Source `json:"system_prompt" wire:"default"`
	Instructions *Source `json:"instructions" wire:"default"`
	Tools        *Source `json:"tools" wire:"default"`
	ToolSchemas  *Source `json:"tool_schemas" wire:"default"`
	ToolOutput   *Source `json:"tool_output" wire:"default"`
	AgentLoop    *Source `json:"agent_loop" wire:"default"`
	Context      *Source `json:"context" wire:"default"`
	Transport    *Source `json:"transport" wire:"default"`
	PiSDK        *string `json:"pi_sdk" wire:"default"` // ignored
}

// MarshalJSON writes every component and the preset as Rust serde does.
func (c Composition) MarshalJSON() ([]byte, error) {
	type wire struct {
		Preset       Source  `json:"preset"`
		SystemPrompt *Source `json:"system_prompt"`
		Instructions *Source `json:"instructions"`
		Tools        *Source `json:"tools"`
		ToolSchemas  *Source `json:"tool_schemas"`
		ToolOutput   *Source `json:"tool_output"`
		AgentLoop    *Source `json:"agent_loop"`
		Context      *Source `json:"context"`
		Transport    *Source `json:"transport"`
		PiSDK        *string `json:"pi_sdk"`
	}
	preset := c.Preset
	if preset == "" {
		preset = SourceRegular
	}
	return json.Marshal(wire{preset, c.SystemPrompt, c.Instructions, c.Tools, c.ToolSchemas, c.ToolOutput, c.AgentLoop, c.Context, c.Transport, c.PiSDK}, json.Deterministic(true))
}

// Source is the resolved source of a part.
func (c Composition) Source(part string) Source {
	var source, fallback *Source
	switch part {
	case "system_prompt":
		source = c.SystemPrompt
	case "instructions":
		source = c.Instructions
	case "tools":
		source = c.Tools
	case "tool_schemas":
		source, fallback = c.ToolSchemas, c.Tools
	case "tool_output":
		if c.ToolOutput == nil {
			return SourceRegular
		}
		source = c.ToolOutput
	case "agent_loop":
		source = c.AgentLoop
	case "context":
		source = c.Context
	case "transport":
		source = c.Transport
	default:
		panic("unknown native component " + part)
	}
	switch {
	case source != nil:
		return *source
	case fallback != nil:
		return *fallback
	case c.Preset != "":
		return c.Preset
	}
	return SourceRegular
}

// UsesSlim reports that at least one part is slim.
func (c Composition) UsesSlim() bool {
	return slices.ContainsFunc(Parts, func(part string) bool { return c.Source(part) == SourceSlim })
}

// Resolved is the record of the composition. version is the Spore version.
func (c Composition) Resolved(version string) jsontext.Value {
	preset := c.Preset
	if preset == "" {
		preset = SourceRegular
	}
	out := map[string]any{"preset": preset, "spore_version": version, "pi_version": nil}
	if c.UsesSlim() {
		out["pi_version"] = PiVersion
	}
	for _, part := range Parts {
		out[part] = c.Source(part)
	}
	return mustEncode(out)
}

// sameProjectionIdentity ignores the fields that a projection survives, so a
// change of model, window, prompt, tools or version keeps the checkpoint.
func sameProjectionIdentity(stored, current jsontext.Value) bool {
	return string(normalizeIdentity(stored)) == string(normalizeIdentity(current))
}

func normalizeIdentity(identity jsontext.Value) jsontext.Value {
	fields := members(identity)
	if fields == nil {
		return mustEncode(identity)
	}
	for _, field := range []string{"model", "context_window", "output_tokens", "retries", "system", "tools"} {
		delete(fields, field)
	}
	if composition := members(fields["composition"]); composition != nil {
		delete(composition, "spore_version")
		for _, field := range append([]string{"preset"}, Parts...) {
			if name, ok := stringOf(composition[field]); ok {
				if source, err := ParseSource(name); err == nil {
					composition[field] = mustEncode(source)
				}
			}
		}
		fields["composition"] = mustEncode(composition)
	}
	return mustEncode(fields)
}

// sessionState returns the entries of the slim projection when composition and
// durable history match, and the history length that they cover.
func sessionState(records []jsontext.Value, history []models.Message, identity jsontext.Value) ([]jsontext.Value, int) {
	var header jsontext.Value
	var latest map[string]jsontext.Value
	var delta []jsontext.Value
	for _, record := range records {
		if recordType(record) != "pi_session" {
			continue
		}
		object := members(record)
		if !sameProjectionIdentity(object["identity"], identity) {
			header, latest = nil, nil
			continue
		}
		data := members(object["data"])
		if value, ok := data["header"]; ok {
			header = value
		}
		if header == nil {
			continue
		}
		var entries []jsontext.Value
		if data["entries"].Kind() == '[' && json.Unmarshal(data["entries"], &entries) == nil {
			latest, delta = object, entries
		}
	}
	if latest == nil {
		return nil, 0
	}
	count, ok := uintMember(latest, "history_count")
	if !ok || count > math.MaxInt || count > uint64(len(history)) {
		return nil, 0
	}
	if hash, _ := stringOf(latest["history_sha256"]); hash != historyHash(history[:count]) {
		return nil, 0
	}
	return append([]jsontext.Value{header}, delta...), int(count)
}

// sessionCheckpoint makes the journal record of a slim projection.
func sessionCheckpoint(data jsontext.Value, history []models.Message, identity jsontext.Value) (jsontext.Value, error) {
	object := members(data)
	if header, ok := object["header"]; object["entries"].Kind() != '[' || ok && recordType(header) != "session" {
		return nil, errors.New("invalid Spore session checkpoint")
	}
	return mustEncode(map[string]any{
		"type": "pi_session", "identity": identity, "history_count": len(history),
		"history_sha256": historyHash(history), "data": data,
	}), nil
}

// historyHash hashes the Rust serialization of the history: struct members in
// declaration order, free-form values with sorted names. Old checkpoints
// depend on it.
func historyHash(history []models.Message) string {
	return digest(historyJSON(history))
}

func historyJSON(history []models.Message) []byte {
	messages := make([]models.Message, len(history))
	for i, message := range history {
		if !isNull(message.ProviderData) {
			message.ProviderData = mustEncode(message.ProviderData)
		}
		message.ToolCalls = slices.Clone(message.ToolCalls)
		for j := range message.ToolCalls {
			message.ToolCalls[j].Arguments = mustEncode(message.ToolCalls[j].Arguments)
		}
		messages[i] = message
	}
	data, err := json.Marshal(messages, jsontext.AllowInvalidUTF8(true), json.Deterministic(true))
	if err != nil {
		return nil
	}
	return data
}

// sessionError is the fixed retry class of a provider error. It never holds a
// provider body. Invalid tool JSON and authorization failures have no class.
func sessionError(err error) string {
	var model *models.Error
	if !errors.As(err, &model) {
		return ""
	}
	for model.Kind == models.RetryExhausted && model.Source != nil {
		model = model.Source
	}
	switch {
	case model.Kind == models.ContextLimit:
		return "context window exceeded"
	case model.Kind == models.IncompleteToolCall:
		return ""
	case model.Kind == models.EmptyReply:
		return "provider returned an empty response"
	case model.CanRetry():
		return "temporary server error"
	}
	return ""
}
