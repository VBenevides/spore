package computeruse

// Runtime records are metadata only; they do not confer authority.
type SessionState string

const (
	Created     SessionState = "created"
	Authorizing SessionState = "authorizing"
	Ready       SessionState = "ready"
	Observing   SessionState = "observing"
	Executing   SessionState = "executing"
	Cancelling  SessionState = "cancelling"
	Closed      SessionState = "closed"
	Failed      SessionState = "failed"
)

type Session struct {
	ID         string       `json:"id"`
	Generation uint64       `json:"generation"`
	Owner      string       `json:"owner"`
	Mode       Mode         `json:"mode"`
	Access     Access       `json:"access"`
	State      SessionState `json:"state"`
}
type Bounds struct {
	X      float64 `json:"x"`
	Y      float64 `json:"y"`
	Width  float64 `json:"width"`
	Height float64 `json:"height"`
}
type Window struct {
	ID           string  `json:"id"`
	AppID        string  `json:"app_id"`
	CompositorID string  `json:"compositor_id"`
	ProcessID    *uint32 `json:"process_id"`
	ProcessStart *uint64 `json:"process_start"`
	Title        string  `json:"title"`
	Bounds       Bounds  `json:"bounds"`
}
type AXNode struct {
	Reference string   `json:"ref"`
	Role      string   `json:"role"`
	Name      string   `json:"name"`
	States    []string `json:"states"`
	Actions   []string `json:"actions"`
	Bounds    *Bounds  `json:"bounds"`
}
type Snapshot struct {
	ID          string   `json:"id"`
	SessionID   string   `json:"session_id"`
	Generation  uint64   `json:"generation"`
	WindowID    string   `json:"window_id"`
	TimestampMS uint64   `json:"timestamp_ms"`
	Nodes       []AXNode `json:"nodes"`
	Truncated   bool     `json:"truncated"`
}
type Frame struct {
	ID             string  `json:"id"`
	SessionID      string  `json:"session_id"`
	Generation     uint64  `json:"generation"`
	WindowID       string  `json:"window_id"`
	WidthPX        uint32  `json:"width_px"`
	HeightPX       uint32  `json:"height_px"`
	Crop           Bounds  `json:"crop"`
	ScaleX         float64 `json:"scale_x"`
	ScaleY         float64 `json:"scale_y"`
	LayoutRevision uint64  `json:"layout_revision"`
	TimestampMS    uint64  `json:"timestamp_ms"`
}
type Observation struct {
	ID          string   `json:"id"`
	SessionID   string   `json:"session_id"`
	Generation  uint64   `json:"generation"`
	WindowID    string   `json:"window_id"`
	TimestampMS uint64   `json:"timestamp_ms"`
	SnapshotID  *string  `json:"snapshot_id"`
	Frame       *Frame   `json:"frame"`
	Warnings    []string `json:"warnings"`
}
type InputLease struct {
	ID          string `json:"id"`
	Owner       string `json:"owner"`
	SessionID   string `json:"session_id"`
	Generation  uint64 `json:"generation"`
	Seat        string `json:"seat"`
	ExpiresAtMS uint64 `json:"expires_at_ms"`
}
type Capability struct {
	Available bool    `json:"available"`
	Reason    *string `json:"reason"`
}
type Capabilities struct {
	Compositor      string     `json:"compositor"`
	WindowCapture   Capability `json:"window_capture"`
	Accessibility   Capability `json:"accessibility"`
	ForegroundInput Capability `json:"foreground_input"`
	BackgroundInput Capability `json:"background_input"`
	WindowList      Capability `json:"window_list"`
	WindowFocus     Capability `json:"window_focus"`
}
