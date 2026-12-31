package server

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/protocol"
)

func clipRunes(text string, limit int) string {
	if limit <= 0 || text == "" {
		return ""
	}
	count := 0
	for index := range text {
		if count == limit {
			return text[:index]
		}
		count++
	}
	return text
}

func displayArguments(name string, arguments jsontext.Value) jsontext.Value {
	var raw map[string]jsontext.Value
	if json.Unmarshal([]byte(arguments), &raw) != nil {
		raw = nil
	}
	field := func(name string) jsontext.Value {
		return raw[name]
	}
	stringField := func(name string, limit int) any {
		value := field(name)
		if len(value) == 0 || value.Kind() != '"' {
			return nil
		}
		var text string
		if json.Unmarshal([]byte(value), &text) != nil {
			return nil
		}
		return clipRunes(text, limit)
	}
	numberField := func(name string) jsontext.Value {
		value := field(name)
		if len(value) == 0 || value.Kind() != '0' {
			return jsontext.Value("null")
		}
		return value
	}
	forwarded := map[string]any{
		"command":    stringField("command", 2048),
		"path":       stringField("path", 2048),
		"action":     stringField("action", 32),
		"id":         stringField("id", 64),
		"session":    stringField("session", 128),
		"timeout_ms": numberField("timeout_ms"),
		"wait_ms":    numberField("wait_ms"),
		"offset":     numberField("offset"),
		"limit":      numberField("limit"),
		"content":    stringField("content", 32768),
		"old_text":   stringField("old_text", 32768),
		"new_text":   stringField("new_text", 32768),
		"task":       stringField("task", 32768),
		"query":      stringField("query", 128),
		"load":       stringField("load", 128),
	}
	if editsValue := field("edits"); len(editsValue) > 0 && editsValue.Kind() == '[' {
		var items []jsontext.Value
		if json.Unmarshal([]byte(editsValue), &items) == nil {
			edits := []map[string]string{}
			remaining := 32768
			for _, item := range items {
				if len(edits) == 64 || remaining == 0 {
					break
				}
				var entry map[string]jsontext.Value
				if json.Unmarshal([]byte(item), &entry) != nil {
					continue
				}
				oldRaw, newRaw := entry["old_text"], entry["new_text"]
				if len(oldRaw) == 0 || len(newRaw) == 0 || oldRaw.Kind() != '"' || newRaw.Kind() != '"' {
					continue
				}
				var oldText, newText string
				if json.Unmarshal([]byte(oldRaw), &oldText) != nil || json.Unmarshal([]byte(newRaw), &newText) != nil {
					continue
				}
				oldText = clipRunes(oldText, min(remaining, 8192))
				remaining -= utf8.RuneCountInString(oldText)
				newText = clipRunes(newText, min(remaining, 8192))
				remaining -= utf8.RuneCountInString(newText)
				edits = append(edits, map[string]string{"old_text": oldText, "new_text": newText})
			}
			if len(edits) > 0 {
				forwarded["edits"] = edits
			}
		}
	}
	// The card shows all of the input, so take it before the fields are cut.
	forwarded[protocol.ShownInputKey] = protocol.ToolInput(name, arguments)
	// A browser command sent as a string can hold typed text.
	if name == "browser_use" {
		delete(forwarded, "command")
	}
	data, err := protocol.Encode(forwarded)
	if err != nil {
		return jsontext.Value("{}")
	}
	return jsontext.Value(data)
}

func forwardAgentEvent(event agent.Event) protocol.EventKind {
	switch value := event.(type) {
	case agent.ApprovalRequestedEvent:
		var request protocol.ApprovalRequest
		if json.Unmarshal([]byte(value.Request), &request) == nil {
			return protocol.ToolApprovalRequestedEvent{Request: request}
		}
		return protocol.NoticeEvent{Message: "approval request was malformed"}
	case agent.PromptSavedEvent:
		return protocol.PageStateEvent{
			Page: protocol.Page{
				PromptID: value.PromptID, Index: max(value.Total-1, 0), Archived: value.Archived,
			},
			Total: value.Total,
		}
	case agent.BtwSavedEvent:
		archived := false
		return protocol.PageStateEvent{
			Page: protocol.Page{
				PromptID: value.PromptID, Index: value.Index, Archived: &archived, Detached: true,
			},
			Total: value.Total,
		}
	case agent.ContextCommittedEvent:
		return protocol.ContextArchivedEvent{Through: value.Through}
	case protocol.ToolStartedEvent:
		value.Arguments = displayArguments(value.Name, value.Arguments)
		return value
	default:
		return event
	}
}
