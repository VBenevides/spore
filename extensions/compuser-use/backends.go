package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"reflect"
)

// BackendKind names a display route, not a detected or verified installation.
type BackendKind string

const (
	SwayBackend     BackendKind = "sway"
	GNOMEBackend    BackendKind = "gnome"
	KDEBackend      BackendKind = "kde"
	X11Backend      BackendKind = "x11"
	XWaylandBackend BackendKind = "xwayland"
	WSLgBackend     BackendKind = "wslg"
	WindowsBackend  BackendKind = "windows"
)

func (k BackendKind) valid() bool {
	switch k {
	case SwayBackend, GNOMEBackend, KDEBackend, X11Backend, XWaylandBackend, WSLgBackend, WindowsBackend:
		return true
	}
	return false
}

// CapabilityGrant separates host-reported technical support from permission.
// Neither bit bypasses the stage gate or the driver's target and approval checks.
type CapabilityGrant struct {
	Supported  bool
	Authorized bool
}

type BackendGrants struct {
	WindowCapture CapabilityGrant
	Accessibility CapabilityGrant
	Input         CapabilityGrant
	WindowList    CapabilityGrant
	WindowFocus   CapabilityGrant
}

// BackendService is supplied by trusted discovery code. Selection never probes
// display sockets, starts a driver, or treats an environment variable as proof.
type BackendService struct {
	ID        string
	Kind      BackendKind
	Available bool
	Grants    BackendGrants
	Driver    Backend
}

type CapabilityReason string

const (
	CapabilityUnavailable CapabilityReason = "unavailable"
	CapabilityUnsupported CapabilityReason = "unsupported"
	CapabilityDenied      CapabilityReason = "permission_denied"
	CapabilityAvailable   CapabilityReason = "available"
)

type CapabilityReport struct {
	Supported  bool             `json:"supported"`
	Authorized bool             `json:"authorized"`
	Reason     CapabilityReason `json:"reason"`
}

type BackendReport struct {
	ID            string           `json:"id"`
	Kind          BackendKind      `json:"kind"`
	Available     bool             `json:"available"`
	NativeWayland bool             `json:"native_wayland"`
	NativeX11     bool             `json:"native_x11"`
	WindowCapture CapabilityReport `json:"window_capture"`
	Accessibility CapabilityReport `json:"accessibility"`
	Input         CapabilityReport `json:"input"`
	WindowList    CapabilityReport `json:"window_list"`
	WindowFocus   CapabilityReport `json:"window_focus"`
}

// SelectedBackend binds one explicit route for its lifetime. Reports are values,
// and driver failure never selects another service. Callers must not copy or
// mutate the trusted driver itself after binding it.
type SelectedBackend struct {
	report BackendReport
	driver Backend
}

func nilDriver(driver Backend) bool {
	if driver == nil {
		return true
	}
	v := reflect.ValueOf(driver)
	switch v.Kind() {
	case reflect.Chan, reflect.Func, reflect.Interface, reflect.Map, reflect.Pointer, reflect.Slice:
		return v.IsNil()
	}
	return false
}

func capabilityReport(available bool, grant CapabilityGrant) CapabilityReport {
	reason := CapabilityAvailable
	switch {
	case !available:
		reason = CapabilityUnavailable
	case !grant.Supported:
		reason = CapabilityUnsupported
	case !grant.Authorized:
		reason = CapabilityDenied
	}
	return CapabilityReport{grant.Supported, grant.Authorized, reason}
}

// SelectBackend requires a host-selected ID even when only one service exists.
// An absent or unavailable route returns a reportable unavailable selection.
// Unknown kinds and duplicate IDs fail before any driver receives a request.
func SelectBackend(ctx context.Context, gate *StageGate, id string, services []BackendService) (*SelectedBackend, *EngineError) {
	if ctx == nil || gate == nil || !validID(id) {
		return nil, Rejected(InvalidRequest)
	}
	seen := make(map[string]bool, len(services))
	var selected BackendService
	for _, service := range services {
		if !validID(service.ID) || !service.Kind.valid() || seen[service.ID] {
			return nil, Rejected(InvalidRequest)
		}
		seen[service.ID] = true
		if service.ID == id {
			selected = service
		}
	}
	available := selected.Available && !nilDriver(selected.Driver)
	grants := selected.Grants
	report := BackendReport{
		ID: id, Kind: selected.Kind, Available: available,
		NativeWayland: selected.Kind == SwayBackend || selected.Kind == GNOMEBackend || selected.Kind == KDEBackend,
		NativeX11:     selected.Kind == X11Backend,
		WindowCapture: capabilityReport(available, grants.WindowCapture),
		Accessibility: capabilityReport(available, grants.Accessibility),
		Input:         capabilityReport(available, grants.Input),
		WindowList:    capabilityReport(available, grants.WindowList),
		WindowFocus:   capabilityReport(available, grants.WindowFocus),
	}
	result := &SelectedBackend{report: report}
	if available {
		var err *EngineError
		result.driver, err = gate.Wrap(ctx, selected.Driver)
		if err != nil {
			return nil, err
		}
	}
	return result, nil
}

func (b *SelectedBackend) Report() BackendReport { return b.report }

func requireCapability(report CapabilityReport) *EngineError {
	switch report.Reason {
	case CapabilityAvailable:
		return nil
	case CapabilityDenied:
		return Rejected(PermissionDenied)
	default:
		return Rejected(Unsupported)
	}
}

// Call retains the normal validated request boundary and the mandatory stage
// wrapper. Capability grants alone never enable capture or input in Stage A.
func (b *SelectedBackend) Call(call *ValidatedCall) (jsontext.Value, *EngineError) {
	if call == nil || call.deadline.IsZero() {
		return nil, Rejected(InvalidRequest)
	}
	if b == nil || b.driver == nil || !b.report.Available {
		return nil, Rejected(Unsupported)
	}
	var required []CapabilityReport
	switch call.request.tool {
	case ToolExecute:
		required = append(required, b.report.Input)
	case ToolObserve:
		var head struct {
			Operation string `json:"operation"`
		}
		if json.Unmarshal(call.request.arguments, &head) != nil {
			return nil, Rejected(InvalidRequest)
		}
		switch head.Operation {
		case "list_windows":
			required = append(required, b.report.WindowList)
		case "search_tree", "tree_page":
			required = append(required, b.report.Accessibility)
		case "state":
			var request ObserveState
			if json.Unmarshal(call.request.arguments, &request) != nil {
				return nil, Rejected(InvalidRequest)
			}
			if request.Include.Screenshot {
				required = append(required, b.report.WindowCapture)
			}
			if request.Include.Accessibility {
				required = append(required, b.report.Accessibility)
			}
		}
	}
	for _, capability := range required {
		if err := requireCapability(capability); err != nil {
			return nil, err
		}
	}
	return b.driver.Call(call)
}
