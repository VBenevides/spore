package computeruse

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// ValidatedCall can only be constructed by Validate. It confers no authority.
// The request bytes cannot be changed through an accessor after validation.
type ValidatedCall struct {
	request  Request
	deadline time.Time
}

func (v *ValidatedCall) Request() Request {
	return Request{v.request.tool, v.request.arguments.Clone()}
}
func (v *ValidatedCall) Deadline() time.Time { return v.deadline }
func (v *ValidatedCall) String() string      { return "ValidatedCall(" + string(v.request.tool) + ")" }
func (v *ValidatedCall) GoString() string    { return v.String() }

// Backend must enforce authorization, identity, capabilities, and cleanup.
type Backend interface {
	Call(*ValidatedCall) (jsontext.Value, *EngineError)
}

func validID(v string) bool {
	if len(v) == 0 || len(v) > 128 {
		return false
	}
	for _, b := range []byte(v) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '_' && b != '-' {
			return false
		}
	}
	return true
}
func validElement(e Element) bool { return validID(e.SnapshotID) && validID(e.Reference) }
func finite(f float64) bool       { return !math.IsNaN(f) && !math.IsInf(f, 0) }
func validPoint(p Point) bool {
	return validID(p.FrameID) && finite(p.XPX) && finite(p.YPX) && p.XPX >= 0 && p.YPX >= 0
}
func validText(s string) bool { return utf8.ValidString(s) && len(s) <= MaxTextBytes }
func validKey(k string) bool {
	const names = " Control Alt Shift Super Enter Escape Tab Space Backspace Delete Left Right Up Down Home End PageUp PageDown F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 "
	if strings.Contains(names, " "+k+" ") && k != "" {
		return true
	}
	r, n := utf8.DecodeRuneInString(k)
	return n == len(k) && n > 0 && utf8.ValidString(k) && !unicode.IsControl(r)
}
func checkInclude(v Include) *EngineError {
	if v.OCR {
		return Rejected(Unsupported)
	}
	return nil
}
func checkAction(a Action, deadline uint64) bool {
	switch v := a.value.(type) {
	case *Click:
		if (v.Element == nil) == (v.Point == nil) || v.Count != nil && (*v.Count < 1 || *v.Count > 3) || v.Button != nil && *v.Button != Left && *v.Button != Middle && *v.Button != Right {
			return false
		}
		return (v.Element == nil || validElement(*v.Element)) && (v.Point == nil || validPoint(*v.Point))
	case *Move:
		return validPoint(v.Point)
	case *Scroll:
		return finite(v.DeltaX) && finite(v.DeltaY) && (v.Target == nil || validElement(*v.Target))
	case *TypeText:
		return validText(v.Text) && v.RequireFocus
	case *Keypress:
		if len(v.Keys) < 1 || len(v.Keys) > 8 {
			return false
		}
		seen := map[string]bool{}
		for _, k := range v.Keys {
			if !validKey(k) || seen[k] {
				return false
			}
			seen[k] = true
		}
		return true
	case *Activate:
		return validElement(v.Element)
	case *SetValue:
		return validElement(v.Element) && validText(v.Value)
	case *FocusWindow:
		return validID(v.WindowID)
	case *WaitFor:
		if v.TimeoutMS < 1 || v.TimeoutMS > deadline {
			return false
		}
		switch c := v.Condition.value.(type) {
		case *Focused:
			return validID(c.WindowID)
		case *Exists:
			return validElement(c.Element)
		case *ValueEquals:
			return validElement(c.Element) && validText(c.Value)
		}
	}
	return false
}

func ValidateVersion(version string) *EngineError {
	a, b, ok := strings.Cut(version, ".")
	for _, v := range []string{a, b} {
		if !ok || len(v) < 1 || len(v) > 9 || len(v) > 1 && v[0] == '0' || strings.Trim(v, "0123456789") != "" {
			return Rejected(IncompatibleVersion)
		}
	}
	if a != "1" {
		return Rejected(IncompatibleVersion)
	}
	return nil
}

// Parse rejects malformed and unknown fields but does not perform semantic
// validation. This separation matches the Rust parsing/validation contract.
func Parse(tool Tool, b []byte) (Request, *EngineError) {
	if len(b) == 0 || len(b) > MaxFrameBytes || !jsontext.Value(b).IsValid() {
		return Request{}, Rejected(InvalidRequest)
	}
	var value any
	var err error
	switch tool {
	case ToolSession:
		value, err = decodeUnion(b, "operation", map[string]func() any{"open": func() any { return new(SessionOpen) }, "status": func() any { return new(SessionControl) }, "capabilities": func() any { return new(SessionControl) }, "cancel": func() any { return new(SessionControl) }, "close": func() any { return new(SessionControl) }})
	case ToolObserve:
		value, err = decodeUnion(b, "operation", map[string]func() any{"list_windows": func() any { return new(ListWindows) }, "state": func() any { return new(ObserveState) }, "search_tree": func() any { return new(SearchTree) }, "tree_page": func() any { return new(TreePage) }})
	case ToolExecute:
		v := new(ExecuteRequest)
		err = protocol.Decode(b, v)
		value = v
	default:
		return Request{}, Rejected(InvalidRequest)
	}
	if err != nil || !enumFields(value) {
		return Request{}, Rejected(InvalidRequest)
	}
	return Request{tool, jsontext.Value(b).Clone()}, nil
}
func enumFields(value any) bool {
	switch v := value.(type) {
	case *SessionOpen:
		return v.Mode == Desktop && (v.RequestedAccess == ReadOnly || v.RequestedAccess == ReadWrite)
	case *ObserveState:
		return (v.Tree == nil || v.Tree.Detail == "compact") && (v.Image == nil || v.Image.Format == "png")
	case *ExecuteRequest:
		if v.Delivery != Foreground && v.Delivery != Background {
			return false
		}
		for _, a := range v.Actions {
			if c, ok := a.value.(*Click); ok && c.Button != nil && *c.Button != Left && *c.Button != Right && *c.Button != Middle {
				return false
			}
		}
	}
	return true
}

// NewRequest converts a typed variant to a strict, detached request.
func NewRequest(tool Tool, variant any) (Request, *EngineError) {
	b, err := json.Marshal(variant)
	if err != nil {
		return Request{}, Rejected(InvalidRequest)
	}
	return Parse(tool, b)
}

// Validate uses trusted clock readings, never timestamps supplied through JSON.
func Validate(request Request, version string, received, now time.Time) (*ValidatedCall, *EngineError) {
	if err := ValidateVersion(version); err != nil {
		return nil, err
	}
	// Reparse to reject an uninitialized request. This also detaches all data.
	r, err := Parse(request.tool, request.arguments)
	if err != nil {
		return nil, err
	}
	timeout, err := validateRequest(r)
	if err != nil {
		if id := r.RequestID(); validID(id) {
			err.RequestID = &id
		}
		return nil, err
	}
	deadline := received.Add(time.Duration(timeout) * time.Millisecond)
	if now.Before(received) || !now.Before(deadline) {
		e := Rejected(Timeout)
		if id := r.RequestID(); id != "" {
			e.RequestID = &id
		}
		return nil, e
	}
	return &ValidatedCall{r, deadline}, nil
}
func validateRequest(r Request) (uint64, *EngineError) {
	bad := func() (uint64, *EngineError) { return 0, Rejected(InvalidRequest) }
	switch r.tool {
	case ToolSession:
		var head struct {
			Operation string `json:"operation"`
			SessionID string `json:"session_id"`
		}
		_ = json.Unmarshal(r.arguments, &head)
		if head.Operation != "open" && !validID(head.SessionID) {
			return bad()
		}
	case ToolObserve:
		var head struct {
			Operation string `json:"operation"`
		}
		_ = json.Unmarshal(r.arguments, &head)
		switch head.Operation {
		case "list_windows":
			var v ListWindows
			_ = protocol.Decode(r.arguments, &v)
			if !validID(v.SessionID) {
				return bad()
			}
		case "state":
			var v ObserveState
			_ = protocol.Decode(r.arguments, &v)
			if !validID(v.SessionID) || !validID(v.Target.WindowID) {
				return bad()
			}
			if err := checkInclude(v.Include); err != nil {
				return 0, err
			}
			if v.Tree != nil && (!v.Include.Accessibility || v.Tree.MaxNodes < 1 || v.Tree.MaxNodes > 500 || v.Tree.MaxBytes < 1 || v.Tree.MaxBytes > 16384) {
				return bad()
			}
			if v.Image != nil && (!v.Include.Screenshot || v.Image.MaxWidth < 1 || v.Image.MaxWidth > 4096) {
				return bad()
			}
		case "search_tree":
			var v SearchTree
			_ = protocol.Decode(r.arguments, &v)
			if !validID(v.SessionID) || !validID(v.SnapshotID) || len(v.Query) > 4096 {
				return bad()
			}
		case "tree_page":
			var v TreePage
			_ = protocol.Decode(r.arguments, &v)
			if !validID(v.SessionID) || !validID(v.SnapshotID) || v.Limit < 1 || v.Limit > 500 {
				return bad()
			}
		}
	case ToolExecute:
		var v ExecuteRequest
		_ = protocol.Decode(r.arguments, &v)
		if !validID(v.RequestID) || !validID(v.SessionID) || !validID(v.ObservationID) || !validID(v.Target.WindowID) || len(v.Actions) < 1 || len(v.Actions) > MaxActions || v.DeadlineMS < 1 || v.DeadlineMS > MaxDeadlineMS {
			return bad()
		}
		if err := checkInclude(v.ObserveAfter); err != nil {
			return 0, err
		}
		for i, a := range v.Actions {
			if !checkAction(a, v.DeadlineMS) {
				e := Rejected(InvalidRequest)
				index := uint64(i)
				e.ActionIndex = &index
				return 0, e
			}
		}
		return v.DeadlineMS, nil
	}
	return 5000, nil
}
func Invoke(backend Backend, request Request, version string, received, now time.Time) (jsontext.Value, *EngineError) {
	call, err := Validate(request, version, received, now)
	if err != nil {
		return nil, err
	}
	value, err := backend.Call(call)
	if err != nil && err.RequestID == nil {
		if id := request.RequestID(); id != "" {
			copy := *err
			copy.RequestID = &id
			err = &copy
		}
	}
	return value, err
}
func InvokeJSON(backend Backend, tool Tool, b []byte, version string, received, now time.Time) (jsontext.Value, *EngineError) {
	if err := ValidateVersion(version); err != nil {
		return nil, err
	}
	request, err := Parse(tool, b)
	if err != nil {
		return nil, err
	}
	return Invoke(backend, request, version, received, now)
}
