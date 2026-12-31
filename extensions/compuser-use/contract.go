// Package computeruse defines provider-independent Computer Use contracts.
// No desktop backend is enabled. Parsing does not grant desktop permissions.
package computeruse

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	SchemaVersion = "1.0"
	MaxFrameBytes = 1_048_576
	MaxActions    = 8
	MaxTextBytes  = 16_384
	MaxDeadlineMS = 30_000
)

type Tool string

const (
	ToolSession Tool = "computer_session"
	ToolObserve Tool = "computer_observe"
	ToolExecute Tool = "computer_execute"
)

type Mode string

const Desktop Mode = "desktop"

type Access string

const (
	ReadOnly  Access = "read_only"
	ReadWrite Access = "read_write"
)

type Delivery string

const (
	Foreground Delivery = "foreground"
	Background Delivery = "background"
)

type Button string

const (
	Left   Button = "left"
	Middle Button = "middle"
	Right  Button = "right"
)

type WindowTarget struct {
	protocol.Closed
	WindowID string `json:"window_id"`
}
type Include struct {
	protocol.Closed
	Accessibility bool `json:"accessibility" wire:"default"`
	Screenshot    bool `json:"screenshot" wire:"default"`
	OCR           bool `json:"ocr" wire:"default"`
}
type TreeOptions struct {
	protocol.Closed
	Detail          string `json:"detail"`
	InteractiveOnly bool   `json:"interactive_only"`
	MaxNodes        uint64 `json:"max_nodes"`
	MaxBytes        uint64 `json:"max_bytes"`
}
type ImageOptions struct {
	protocol.Closed
	MaxWidth uint32 `json:"max_width"`
	Format   string `json:"format"`
}
type Element struct {
	protocol.Closed
	SnapshotID string `json:"snapshot_id"`
	Reference  string `json:"ref"`
}
type Point struct {
	protocol.Closed
	FrameID string  `json:"frame_id"`
	XPX     float64 `json:"x_px"`
	YPX     float64 `json:"y_px"`
}

// Union variants are sealed. Concrete variants remain convenient for Go callers.
type SessionRequest interface{ sessionRequest() }
type SessionOpen struct {
	protocol.Closed
	Operation       string `json:"operation"`
	Mode            Mode   `json:"mode"`
	RequestedAccess Access `json:"requested_access"`
}

func (SessionOpen) sessionRequest() {}

type SessionControl struct {
	protocol.Closed
	Operation string `json:"operation"`
	SessionID string `json:"session_id"`
}

func (SessionControl) sessionRequest() {}

type ObserveRequest interface{ observeRequest() }
type ListWindows struct {
	protocol.Closed
	Operation string `json:"operation"`
	SessionID string `json:"session_id"`
}

func (ListWindows) observeRequest() {}

type ObserveState struct {
	protocol.Closed
	Operation string        `json:"operation"`
	SessionID string        `json:"session_id"`
	Target    WindowTarget  `json:"target"`
	Include   Include       `json:"include"`
	Tree      *TreeOptions  `json:"tree"`
	Image     *ImageOptions `json:"image"`
}

func (ObserveState) observeRequest() {}

type SearchTree struct {
	protocol.Closed
	Operation  string `json:"operation"`
	SessionID  string `json:"session_id"`
	SnapshotID string `json:"snapshot_id"`
	Query      string `json:"query"`
}

func (SearchTree) observeRequest() {}

type TreePage struct {
	protocol.Closed
	Operation  string `json:"operation"`
	SessionID  string `json:"session_id"`
	SnapshotID string `json:"snapshot_id"`
	Offset     uint64 `json:"offset"`
	Limit      uint64 `json:"limit"`
}

func (TreePage) observeRequest() {}

type Condition struct{ value any }

func NewCondition(value any) (Condition, error) {
	b, e := json.Marshal(value)
	if e != nil {
		return Condition{}, Rejected(InvalidRequest)
	}
	var c Condition
	e = c.UnmarshalJSON(b)
	return c, e
}
func (c Condition) Value() any                   { return c.value }
func (c Condition) MarshalJSON() ([]byte, error) { return json.Marshal(c.value) }
func (c *Condition) UnmarshalJSON(b []byte) error {
	v, e := decodeUnion(b, "type", map[string]func() any{"focused": func() any { return new(Focused) }, "exists": func() any { return new(Exists) }, "value_equals": func() any { return new(ValueEquals) }})
	c.value = v
	return e
}

type Focused struct {
	protocol.Closed
	Type     string `json:"type"`
	WindowID string `json:"window_id"`
}
type Exists struct {
	protocol.Closed
	Type    string  `json:"type"`
	Element Element `json:"element"`
}
type ValueEquals struct {
	protocol.Closed
	Type    string  `json:"type"`
	Element Element `json:"element"`
	Value   string  `json:"value"`
}

type Action struct{ value any }

func NewAction(value any) (Action, error) {
	b, e := json.Marshal(value)
	if e != nil {
		return Action{}, Rejected(InvalidRequest)
	}
	var a Action
	e = a.UnmarshalJSON(b)
	return a, e
}
func (a Action) Value() any                   { return a.value }
func (a Action) MarshalJSON() ([]byte, error) { return json.Marshal(a.value) }
func (a *Action) UnmarshalJSON(b []byte) error {
	v, e := decodeUnion(b, "type", map[string]func() any{
		"click": func() any { return new(Click) }, "move": func() any { return new(Move) }, "scroll": func() any { return new(Scroll) }, "type_text": func() any { return new(TypeText) }, "keypress": func() any { return new(Keypress) }, "activate": func() any { return new(Activate) }, "set_value": func() any { return new(SetValue) }, "focus_window": func() any { return new(FocusWindow) }, "wait_for": func() any { return new(WaitFor) },
	})
	a.value = v
	return e
}

type Click struct {
	protocol.Closed
	Type    string   `json:"type"`
	Element *Element `json:"element"`
	Point   *Point   `json:"point"`
	Button  *Button  `json:"button"`
	Count   *uint8   `json:"count"`
}
type Move struct {
	protocol.Closed
	Type  string `json:"type"`
	Point Point  `json:"point"`
}
type Scroll struct {
	protocol.Closed
	Type   string   `json:"type"`
	DeltaX float64  `json:"delta_x"`
	DeltaY float64  `json:"delta_y"`
	Target *Element `json:"target"`
}
type TypeText struct {
	protocol.Closed
	Type         string `json:"type"`
	Text         string `json:"text"`
	RequireFocus bool   `json:"require_focus"`
}
type Keypress struct {
	protocol.Closed
	Type string   `json:"type"`
	Keys []string `json:"keys"`
}
type Activate struct {
	protocol.Closed
	Type    string  `json:"type"`
	Element Element `json:"element"`
}
type SetValue struct {
	protocol.Closed
	Type    string  `json:"type"`
	Element Element `json:"element"`
	Value   string  `json:"value"`
}
type FocusWindow struct {
	protocol.Closed
	Type     string `json:"type"`
	WindowID string `json:"window_id"`
}
type WaitFor struct {
	protocol.Closed
	Type      string    `json:"type"`
	Condition Condition `json:"condition"`
	TimeoutMS uint64    `json:"timeout_ms"`
}

type ExecuteRequest struct {
	protocol.Closed
	RequestID     string       `json:"request_id"`
	SessionID     string       `json:"session_id"`
	ObservationID string       `json:"observation_id"`
	Target        WindowTarget `json:"target"`
	Delivery      Delivery     `json:"delivery"`
	Actions       []Action     `json:"actions"`
	ObserveAfter  Include      `json:"observe_after" wire:"default"`
	DeadlineMS    uint64       `json:"deadline_ms"`
}

// Request is an immutable parsed request. Its accessors return detached copies.
type Request struct {
	tool      Tool
	arguments jsontext.Value
}

func (r Request) Tool() Tool { return r.tool }
func (r Request) RequestID() string {
	if r.tool != ToolExecute {
		return ""
	}
	var v map[string]jsontext.Value
	_ = json.Unmarshal(r.arguments, &v)
	var id string
	_ = json.Unmarshal(v["request_id"], &id)
	return id
}
func (r Request) Arguments() jsontext.Value { return r.arguments.Clone() }
func decodeUnion(b []byte, discriminator string, variants map[string]func() any) (any, error) {
	var obj map[string]jsontext.Value
	if json.Unmarshal(b, &obj) != nil {
		return nil, Rejected(InvalidRequest)
	}
	var tag string
	if json.Unmarshal(obj[discriminator], &tag) != nil || variants[tag] == nil {
		return nil, Rejected(InvalidRequest)
	}
	out := variants[tag]()
	if protocol.Decode(b, out) != nil {
		return nil, Rejected(InvalidRequest)
	}
	return out, nil
}

type ErrorCode string

const (
	PermissionDenied      ErrorCode = "PERMISSION_DENIED"
	ApprovalRequired      ErrorCode = "APPROVAL_REQUIRED"
	Unsupported           ErrorCode = "UNSUPPORTED"
	BackgroundUnavailable ErrorCode = "BACKGROUND_UNAVAILABLE"
	TargetNotFound        ErrorCode = "TARGET_NOT_FOUND"
	StaleSnapshot         ErrorCode = "STALE_SNAPSHOT"
	StaleFrame            ErrorCode = "STALE_FRAME"
	TargetChanged         ErrorCode = "TARGET_CHANGED"
	InputBusy             ErrorCode = "INPUT_BUSY"
	UserIntervened        ErrorCode = "USER_INTERVENED"
	Timeout               ErrorCode = "TIMEOUT"
	OutcomeUnknown        ErrorCode = "OUTCOME_UNKNOWN"
	Cancelled             ErrorCode = "CANCELLED"
	Internal              ErrorCode = "INTERNAL"
	InvalidRequest        ErrorCode = "INVALID_REQUEST"
	IncompatibleVersion   ErrorCode = "INCOMPATIBLE_VERSION"
)

// Dispatched has exactly three wire values: false, true, and "unknown".
type Dispatched uint8

const (
	NotDispatched Dispatched = iota
	WasDispatched
	DispatchUnknown
)

func (d Dispatched) MarshalJSON() ([]byte, error) {
	switch d {
	case NotDispatched:
		return []byte("false"), nil
	case WasDispatched:
		return []byte("true"), nil
	case DispatchUnknown:
		return []byte(`"unknown"`), nil
	}
	return nil, fmt.Errorf("invalid dispatch state")
}
func (d *Dispatched) UnmarshalJSON(b []byte) error {
	switch string(b) {
	case "false":
		*d = NotDispatched
	case "true":
		*d = WasDispatched
	case `"unknown"`:
		*d = DispatchUnknown
	default:
		return Rejected(InvalidRequest)
	}
	return nil
}

type EngineError struct {
	protocol.Closed
	Code        ErrorCode  `json:"code"`
	Retryable   bool       `json:"retryable"`
	Dispatched  Dispatched `json:"dispatched"`
	RequestID   *string    `json:"request_id"`
	ActionIndex *uint64    `json:"action_index"`
	Message     string     `json:"message"`
	Recovery    string     `json:"recovery"`
}

func (e *EngineError) Error() string { return e.Message }
func Rejected(code ErrorCode) *EngineError {
	return &EngineError{Code: code, Message: "The request cannot proceed.", Recovery: "Check the contract and capabilities before another request."}
}
func UnknownOutcome(id string, index uint64) *EngineError {
	return &EngineError{Code: OutcomeUnknown, Dispatched: DispatchUnknown, RequestID: &id, ActionIndex: &index, Message: "The action outcome is unknown.", Recovery: "Observe the target before another attempt. Do not replay input automatically."}
}
