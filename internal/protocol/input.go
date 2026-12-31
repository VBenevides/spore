package protocol

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

// Version is the wire protocol version.
const Version = 1

var (
	errSteering = errors.New("invalid protocol request: invalid steering input")
	errQuestion = errors.New("invalid protocol request: invalid structured question")
	errAnswer   = errors.New("invalid protocol request: invalid structured answer")
)

func isASCIIName(value string, max int) bool {
	if value == "" || len(value) > max {
		return false
	}
	for _, c := range []byte(value) {
		isAlnum := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9'
		if !isAlnum && c != '-' && c != '_' {
			return false
		}
	}
	return true
}

func isBounded(value string, max int) bool { return value != "" && len(value) <= max }

func isBlank(value string) bool { return strings.TrimSpace(value) == "" }

// ValidDisplaySession reports whether value is a session identity.
func ValidDisplaySession(value string) bool { return isASCIIName(value, 80) }

func validProvider(value string) bool { return isASCIIName(value, 64) }

func validAccountID(value string) bool { return isASCIIName(value, 128) }

func validLabel(label string) bool {
	label = strings.TrimSpace(label)
	return label != "" && utf8.RuneCountInString(label) <= 80 &&
		!strings.ContainsFunc(label, func(r rune) bool {
			return unicode.IsControl(r) || r == '/' || r == '\\'
		})
}

// SensitiveInput is user-entered authentication input. Formatting never shows it.
type SensitiveInput struct{ value string }

// NewSensitiveInput wraps value.
func NewSensitiveInput(value string) SensitiveInput { return SensitiveInput{value} }

// Expose returns the secret.
func (s SensitiveInput) Expose() string { return s.value }

// Format redacts the value for every format verb.
func (s SensitiveInput) Format(f fmt.State, _ rune) {
	if _, err := fmt.Fprint(f, "[REDACTED]"); err != nil {
		return
	}
}

// MarshalJSON writes the value for the wire.
func (s SensitiveInput) MarshalJSON() ([]byte, error) { return json.Marshal(s.value) }

// UnmarshalJSON reads a JSON string.
func (s *SensitiveInput) UnmarshalJSON(data []byte) error {
	if bytes.Equal(data, []byte("null")) {
		return errors.New("expected a string")
	}
	return json.Unmarshal(data, &s.value)
}

// SteeringInput is text added to a running turn.
type SteeringInput struct {
	Session string `json:"session"`
	TurnID  string `json:"turn_id"`
	ID      string `json:"id"`
	Text    string `json:"text"`
}

func (SteeringInput) closed() {}

// Validate checks the identities and bounds.
func (s SteeringInput) Validate() error {
	if !ValidDisplaySession(s.Session) || !isBounded(s.TurnID, 128) ||
		!isASCIIName(s.ID, 64) || isBlank(s.Text) || len(s.Text) > 8192 {
		return errSteering
	}
	return nil
}

// Question is a structured question for the user.
type Question struct {
	ID          string   `json:"id"`
	SessionID   string   `json:"session_id"`
	Text        string   `json:"text"`
	Options     []string `json:"options"`
	Multiple    bool     `json:"multiple"`
	AllowCustom bool     `json:"allow_custom"`
}

func (Question) closed() {}

// Validate checks the identities, bounds, and option uniqueness.
func (q Question) Validate() error {
	if !ValidDisplaySession(q.SessionID) || !isBounded(q.ID, 128) || !isBounded(q.Text, 2000) ||
		len(q.Options) < 1 || len(q.Options) > 8 {
		return errQuestion
	}
	for i, option := range q.Options {
		if isBlank(option) || len(option) > 256 || strings.ContainsFunc(option, unicode.IsControl) ||
			slices.Contains(q.Options[:i], option) {
			return errQuestion
		}
	}
	return nil
}

// QuestionAnswer is the reply to a Question.
type QuestionAnswer struct {
	QuestionID string  `json:"question_id"`
	Session    string  `json:"session"`
	Selections []uint  `json:"selections"`
	Custom     *string `json:"custom"`
	Cancel     bool    `json:"cancel"`
}

func (QuestionAnswer) closed() {}

// Validate checks the identities, bounds, and cancel rules.
func (a QuestionAnswer) Validate() error {
	if !ValidDisplaySession(a.Session) || !isBounded(a.QuestionID, 128) || len(a.Selections) > 8 ||
		a.Custom != nil && (isBlank(*a.Custom) || len(*a.Custom) > 2000) ||
		a.Cancel && (len(a.Selections) > 0 || a.Custom != nil) {
		return errAnswer
	}
	for i, selection := range a.Selections {
		if selection >= 8 || slices.Contains(a.Selections[:i], selection) {
			return errAnswer
		}
	}
	return nil
}
