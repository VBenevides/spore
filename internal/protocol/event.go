package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"unicode/utf8"
)

// Event is one server event.
type Event struct {
	Sequence uint64
	TurnID   *string
	Kind     EventKind
}

type eventDecoder func(data jsontext.Value) (EventKind, error)

func newUnitEvent[T EventKind]() eventDecoder {
	return func(data jsontext.Value) (EventKind, error) {
		var kind T
		if data != nil && data.Kind() != 'n' {
			return nil, fmt.Errorf("%s takes no data", kind.EventName())
		}
		return kind, nil
	}
}

func newEvent[T EventKind]() eventDecoder {
	return func(data jsontext.Value) (EventKind, error) {
		var kind T
		if data.Kind() != '{' {
			return nil, fmt.Errorf("%s needs a data object", kind.EventName())
		}
		if err := Decode(data, &kind); err != nil {
			return nil, err
		}
		return kind, nil
	}
}

// MarshalJSON writes the event.
func (e Event) MarshalJSON() ([]byte, error) {
	message := struct {
		Sequence uint64    `json:"sequence"`
		TurnID   *string   `json:"turn_id"`
		Event    string    `json:"event"`
		Data     EventKind `json:"data,omitzero"`
	}{e.Sequence, e.TurnID, e.Kind.EventName(), e.Kind}
	if unit, err := events[message.Event]()(nil); err == nil && unit != nil {
		message.Data = nil
	}
	return json.Marshal(message, jsontext.AllowInvalidUTF8(true))
}

// UnmarshalJSON reads an event.
func (e *Event) UnmarshalJSON(data []byte) error {
	var message struct {
		Sequence uint64         `json:"sequence"`
		TurnID   *string        `json:"turn_id"`
		Event    string         `json:"event"`
		Data     jsontext.Value `json:"data" wire:"default"`
	}
	if err := Decode(data, &message); err != nil {
		return err
	}
	decoder, ok := events[message.Event]
	if !ok {
		return fmt.Errorf("unknown event %q", message.Event)
	}
	kind, err := decoder()(message.Data)
	if err != nil {
		return err
	}
	*e = Event{message.Sequence, message.TurnID, kind}
	return nil
}

// Result is a successful response.
func Result(id string, value any) ([]byte, error) {
	return Encode(map[string]any{"jsonrpc": "2.0", "id": id, "result": value})
}

// ErrorResponse is a failed response. A nil id means an unreadable request.
func ErrorResponse(id *string, code int, message string) ([]byte, error) {
	return Encode(map[string]any{"jsonrpc": "2.0", "id": id, "error": map[string]any{"code": code, "message": message}})
}

// Notification wraps an event for the wire.
func Notification(event Event) ([]byte, error) {
	return Encode(map[string]any{"jsonrpc": "2.0", "method": "event", "params": event})
}

// RequestIDs rejects a repeated request id within a bounded budget.
type RequestIDs struct {
	ids      map[string]struct{}
	capacity int
}

// NewRequestIDs returns a set that holds capacity identities.
func NewRequestIDs(capacity int) *RequestIDs {
	return &RequestIDs{map[string]struct{}{}, capacity}
}

// Reserve records id.
func (r *RequestIDs) Reserve(id string) error {
	if _, ok := r.ids[id]; ok {
		return invalid("duplicate request id")
	}
	if len(r.ids) >= r.capacity {
		return invalid("request id budget exhausted; reconnect")
	}
	r.ids[id] = struct{}{}
	return nil
}

type turnText struct {
	text     []byte
	display  string
	finished bool
}

// Transcript collects the output text of each turn. The zero value is ready.
type Transcript struct{ turns map[string]*turnText }

func (t *Transcript) turn(name string) *turnText {
	if t.turns == nil {
		t.turns = map[string]*turnText{}
	}
	if t.turns[name] == nil {
		t.turns[name] = &turnText{}
	}
	return t.turns[name]
}

// Delta appends text to an unfinished turn.
func (t *Transcript) Delta(turn, text string) {
	if entry := t.turn(turn); !entry.finished && text != "" {
		entry.text = append(entry.text, text...)
		entry.display = ""
	}
}

// Discard removes at least count bytes from the end of an unfinished turn.
func (t *Transcript) Discard(turn string, count uint) {
	entry := t.turns[turn]
	if entry == nil || entry.finished {
		return
	}
	keep := len(entry.text) - int(min(count, uint(len(entry.text))))
	for keep < len(entry.text) && keep > 0 && !utf8.RuneStart(entry.text[keep]) {
		keep--
	}
	if keep != len(entry.text) {
		entry.display = ""
	}
	if keep == 0 {
		entry.text = nil
	} else if cap(entry.text) > 64*1024 && keep < cap(entry.text)/4 {
		entry.text = append([]byte(nil), entry.text[:keep]...)
	} else {
		entry.text = entry.text[:keep]
	}
}

// Finish replaces the text of a turn and closes it. Final strings are immutable.
func (t *Transcript) Finish(turn, text string) {
	*t.turn(turn) = turnText{display: text, finished: true}
}

// Text returns the text of a known turn.
func (t *Transcript) Text(turn string) (string, bool) {
	entry := t.turns[turn]
	if entry == nil {
		return "", false
	}
	if !entry.finished && entry.display == "" && len(entry.text) != 0 {
		entry.display = string(entry.text)
	}
	return entry.display, true
}

// Finished reports whether the turn is closed.
func (t *Transcript) Finished(turn string) bool {
	entry := t.turns[turn]
	return entry != nil && entry.finished
}
