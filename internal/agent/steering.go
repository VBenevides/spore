package agent

import (
	"encoding/json/jsontext"
	"errors"
	"slices"
	"strings"
	"sync"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxSteeringInputs = 8
	maxSteeringText   = 8192
)

// SteeringInput is text that the user adds to a running turn.
type SteeringInput struct{ ID, Text string }

type queuedInput struct {
	SteeringInput
	applied bool
}

// Steering is the bounded mailbox of the active turn. Only the loop that owns
// the journal applies input.
type Steering struct {
	mu     sync.Mutex
	turn   string
	active bool
	inputs []queuedInput
}

// Begin opens the mailbox for a turn.
func (s *Steering) Begin(turn string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.active {
		return stopped("steering mailbox already has an active turn")
	}
	s.turn, s.active, s.inputs = turn, true, nil
	return nil
}

func validSteering(input SteeringInput) bool {
	return input.ID != "" && len(input.ID) <= 64 &&
		!strings.ContainsFunc(input.ID, func(r rune) bool {
			return (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '-' && r != '_'
		}) && strings.TrimSpace(input.Text) != "" && len(input.Text) <= maxSteeringText
}

// Queue adds input. It reports that an equal input was already applied.
func (s *Steering) Queue(turn string, input SteeringInput) (bool, error) {
	if !validSteering(input) {
		return false, stopped("invalid bounded steering input")
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.active || s.turn != turn {
		return false, stopped("stale steering turn identity")
	}
	if i := slices.IndexFunc(s.inputs, func(q queuedInput) bool { return q.ID == input.ID }); i >= 0 {
		if s.inputs[i].Text != input.Text {
			return false, stopped("steering identity reused with different text")
		}
		return s.inputs[i].applied, nil
	}
	if len(s.inputs) >= maxSteeringInputs {
		return false, stopped("steering limit of eight inputs reached")
	}
	s.inputs = append(s.inputs, queuedInput{SteeringInput: input})
	return false, nil
}

// Finish closes the mailbox and returns the inputs that were not applied.
func (s *Steering) Finish() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	var rejected []string
	for _, input := range s.inputs {
		if !input.applied {
			rejected = append(rejected, input.ID)
		}
	}
	s.turn, s.active, s.inputs = "", false, nil
	return rejected
}

func (s *Steering) pending() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.ContainsFunc(s.inputs, func(q queuedInput) bool { return !q.applied })
}

// apply saves each waiting input and adds it to the current prompt.
func (s *Steering) apply(promptID uint64, store SessionStore, history []models.Message) ([]SteeringInput, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	var applied []SteeringInput
	for i := range s.inputs {
		input := &s.inputs[i]
		if input.applied {
			continue
		}
		current := -1
		for index := range history {
			if history[index].Role == "user" {
				current = index
			}
		}
		if current < 0 {
			return applied, stopped("steering lacks a current prompt")
		}
		record := mustEncode(map[string]any{"type": "steering", "prompt_id": promptID, "id": input.ID, "text": input.Text})
		if err := store.Append(record); err != nil {
			return applied, &StorageError{err}
		}
		appendSteering(&history[current], input.Text)
		input.applied = true
		applied = append(applied, input.SteeringInput)
	}
	return applied, nil
}

func appendSteering(message *models.Message, text string) {
	message.Text += "\n\n[Additional input from the user during this interaction]\n" + text
}

var errSteeringRecord = errors.New("invalid steering record; original journal retained")

// ValidateSteeringRecords checks that each steering record belongs to the
// prompt before it.
func ValidateSteeringRecords(records []jsontext.Value) error {
	var prompt uint64
	ended := false
	ids := map[string]bool{}
	for index, record := range records {
		kind := RecordKind(record)
		switch {
		case kind == "message" && RecordRole(record) == "user":
			prompt, ended = uint64(index)+1, false
			clear(ids)
		case kind == "interaction_timing":
			ended = true
		case kind == "steering":
			var entry struct {
				protocol.Closed
				Type     string `json:"type"`
				PromptID uint64 `json:"prompt_id"`
				ID       string `json:"id"`
				Text     string `json:"text"`
			}
			if err := protocol.Decode(record, &entry); err != nil {
				return err
			}
			if entry.Type != "steering" || ended || prompt == 0 || entry.PromptID != prompt ||
				ids[entry.ID] || !validSteering(SteeringInput{entry.ID, entry.Text}) {
				return errSteeringRecord
			}
			ids[entry.ID] = true
			if len(ids) > maxSteeringInputs {
				return errSteeringRecord
			}
		}
	}
	return nil
}
