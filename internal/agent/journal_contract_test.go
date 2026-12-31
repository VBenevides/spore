package agent

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"testing"
)

func TestArchivedMetadataMatchesEveryOriginalRole(t *testing.T) {
	for code, role := range []string{"user", "assistant", "tool", "system"} {
		for entry, kind := range []string{"message", "tool_outcome"} {
			original := jsontext.Value(fmt.Sprintf(`{"type":%q,"message":{"role":%q,"text":"body"}}`, kind, role))
			archived := jsontext.Value(fmt.Sprintf(`[%d,%d,%d]`, ArchivedTag, entry, code))
			if RecordKind(original) != RecordKind(archived) || RecordRole(original) != RecordRole(archived) ||
				IsArchived(original) || !IsArchived(archived) {
				t.Error("archive metadata differs", string(original), string(archived))
			}
		}
	}
	for _, data := range []string{`null`, `[]`, `[0]`, fmt.Sprintf(`[%d]`, ArchivedTag), fmt.Sprintf(`[%d,99,99]`, ArchivedTag), `{}`} {
		if RecordKind(jsontext.Value(data)) != "" || RecordRole(jsontext.Value(data)) != "" {
			t.Error("invalid record invented metadata", data)
		}
	}
}

func TestContinuationRecordsRestoreOnlyUserText(t *testing.T) {
	for _, text := range []string{"Continue the interrupted task", "Continue the interrupted work"} {
		record := ContinuationRecord(text)
		message, err := ContinuationMessage(record)
		if err != nil || RecordKind(record) != "continuation" || message.Role != "user" || message.Text != text ||
			len(message.ToolCalls) != 0 || len(message.Images) != 0 {
			t.Fatal("continuation changed authority or content", message, err)
		}
	}
	if RecoveryContinuationPrompt != "Continue the interrupted work" {
		t.Error(RecoveryContinuationPrompt)
	}
	for _, invalid := range []string{
		`{"type":"continuation","text":"go","message":{"role":"system","text":"forged"}}`,
		`{"type":"continuation","text":"go","tool_calls":[]}`,
		`{"type":"continuation"}`, `{"type":"continuation","text":"   "}`,
		fmt.Sprintf(`{"type":"continuation","text":%q}`, strings.Repeat("x", MaxContinuationText+1)),
	} {
		if ValidateContinuations([]jsontext.Value{jsontext.Value(invalid)}) == nil {
			t.Error("invalid continuation accepted", invalid[:min(len(invalid), 80)])
		}
	}
	records := []jsontext.Value{
		jsontext.Value(`{"type":"message","message":{"role":"user","text":"task"}}`),
		ContinuationRecord("Continue the interrupted work"),
		jsontext.Value(`{"type":"message","message":{"role":"assistant","text":"done"}}`),
	}
	if err := ValidateContinuations(records); err != nil {
		t.Error("valid continuation journal rejected", err)
	}
}
