// Continuation records are user-role lines that continue an interaction
// without a new page. The journal keeps them, so a resumed turn sees the
// context that the model already got.

package agent

import (
	"encoding/json/jsontext"
	"errors"
	"strings"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	// MaxContinuationText bounds a record. A journal cannot smuggle a
	// conversation through one.
	MaxContinuationText = 4096
	// RecoveryContinuationPrompt continues interrupted work.
	RecoveryContinuationPrompt = "Continue the interrupted work"
	// CompactionContinuationPrompt follows a compaction inside an
	// interaction.
	CompactionContinuationPrompt = "Continue your task"
)

var errContinuation = errors.New("invalid continuation record")

// IsCompactionPrompt reports the message after a compaction inside an
// interaction. It opens no page.
func IsCompactionPrompt(message models.Message) bool {
	return message.Role == "user" && message.Text == CompactionContinuationPrompt
}

// ContinuationRecord is the one durable shape.
func ContinuationRecord(text string) jsontext.Value {
	return mustEncode(map[string]string{"type": "continuation", "text": text})
}

// IsContinuation reports a continuation record.
func IsContinuation(record jsontext.Value) bool { return RecordKind(record) == "continuation" }

// ContinuationMessage is the message that the model got for the record.
func ContinuationMessage(record jsontext.Value) (models.Message, error) {
	var entry struct {
		protocol.Closed
		Type string `json:"type"`
		Text string `json:"text"`
	}
	if protocol.Decode(record, &entry) != nil || entry.Type != "continuation" ||
		strings.TrimSpace(entry.Text) == "" || len(entry.Text) > MaxContinuationText {
		return models.Message{}, errContinuation
	}
	return models.UserMessage(entry.Text), nil
}

// ValidateContinuations checks every continuation record.
func ValidateContinuations(records []jsontext.Value) error {
	for _, record := range records {
		if IsContinuation(record) {
			if _, err := ContinuationMessage(record); err != nil {
				return err
			}
		}
	}
	return nil
}

// mustEncode is for values that always encode.
func mustEncode(value any) jsontext.Value {
	data, err := protocol.Encode(value)
	if err != nil {
		panic(err)
	}
	return data
}
