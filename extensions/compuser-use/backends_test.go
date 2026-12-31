package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
	"time"
)

func serviceFixture(id string, kind BackendKind, driver Backend) BackendService {
	grant := CapabilityGrant{Supported: true, Authorized: true}
	return BackendService{ID: id, Kind: kind, Available: true, Driver: driver,
		Grants: BackendGrants{WindowCapture: grant, Accessibility: grant, Input: grant, WindowList: grant, WindowFocus: grant}}
}

func selectedFixture(t *testing.T, id string, services []BackendService) *SelectedBackend {
	t.Helper()
	gate, _ := stageFixture(t)
	selected, err := SelectBackend(t.Context(), gate, id, services)
	if err != nil {
		t.Fatal(err)
	}
	return selected
}

func invokeSelected(t *testing.T, selected Backend, tool Tool, raw string, version string) *EngineError {
	t.Helper()
	now := time.Now()
	_, err := InvokeJSON(selected, tool, []byte(raw), version, now, now)
	return err
}

func TestBackendE1MissingServiceNeverStartsOrFallsBack(t *testing.T) {
	for _, services := range [][]BackendService{nil, {serviceFixture("other", GNOMEBackend, new(counter))}} {
		selected := selectedFixture(t, "requested", services)
		report := selected.Report()
		if report.ID != "requested" || report.Available || report.WindowCapture.Reason != CapabilityUnavailable {
			t.Fatal(report)
		}
		if err := invokeSelected(t, selected, ToolSession, `{"operation":"status","session_id":"ses_fixture"}`, SchemaVersion); err == nil || err.Code != Unsupported {
			t.Fatal(err)
		}
		for _, service := range services {
			if service.Driver.(*counter).calls != 0 {
				t.Fatal("unselected service received a request")
			}
		}
	}
}

func TestBackendE2ExplicitSelectionStaysStable(t *testing.T) {
	for _, single := range []bool{false, true} {
		first, second := new(counter), new(counter)
		services := []BackendService{serviceFixture("first", SwayBackend, first)}
		want := "first"
		if !single {
			services = append(services, serviceFixture("second", GNOMEBackend, second))
			want = "second"
		}
		selected := selectedFixture(t, want, services)
		if first.calls != 0 || second.calls != 0 {
			t.Fatal("selection invoked a driver")
		}
		services[0].Available = false
		services[0].Driver = nil
		for range 2 {
			if err := invokeSelected(t, selected, ToolSession, `{"operation":"status","session_id":"ses_fixture"}`, SchemaVersion); err != nil {
				t.Fatal(err)
			}
		}
		report := selected.Report()
		if report.ID != want || !report.Available {
			t.Fatal(report)
		}
		report.ID = "changed"
		report.Input.Authorized = false
		if selected.Report().ID != want || !selected.Report().Input.Authorized {
			t.Fatal("report accessor changed retained configuration")
		}
		if single && (first.calls != 2 || second.calls != 0) || !single && (first.calls != 0 || second.calls != 2) {
			t.Fatal(first.calls, second.calls)
		}
	}
	gate, _ := stageFixture(t)
	if _, err := SelectBackend(t.Context(), gate, "", []BackendService{serviceFixture("only", SwayBackend, new(counter))}); err == nil {
		t.Fatal("single service was selected implicitly")
	}
}

func TestBackendE3NativeAndXWaylandLabelsStaySeparate(t *testing.T) {
	for _, kind := range []BackendKind{SwayBackend, GNOMEBackend, KDEBackend, X11Backend, XWaylandBackend, WSLgBackend, WindowsBackend} {
		driver := new(counter)
		report := selectedFixture(t, "fixture", []BackendService{serviceFixture("fixture", kind, driver)}).Report()
		wayland := kind == SwayBackend || kind == GNOMEBackend || kind == KDEBackend
		if report.Kind != kind || report.NativeWayland != wayland || report.NativeX11 != (kind == X11Backend) || driver.calls != 0 {
			t.Fatal(report, driver.calls)
		}
		b, err := json.Marshal(report)
		if err != nil || !jsontext.Value(b).IsValid() {
			t.Fatal(err)
		}
	}
}

func TestBackendE4StrictFieldsAndVersionsPrecedeDispatch(t *testing.T) {
	driver := new(counter)
	selected := selectedFixture(t, "fixture", []BackendService{serviceFixture("fixture", SwayBackend, driver)})
	for _, row := range []struct{ raw, version string }{
		{`{"operation":"status"}`, SchemaVersion},
		{`{"operation":"status","session_id":"ses_fixture","backend":"other"}`, SchemaVersion},
		{`{"operation":"status","operation":"close","session_id":"ses_fixture"}`, SchemaVersion},
		{`{"operation":"status","session_id":"ses_fixture"}`, "2.0"},
		{`{"operation":"status","session_id":"ses_fixture"}`, ""},
	} {
		if err := invokeSelected(t, selected, ToolSession, row.raw, row.version); err == nil || err.Dispatched != NotDispatched {
			t.Fatal(err)
		}
	}
	if driver.calls != 0 {
		t.Fatal("invalid request reached selected driver")
	}
}

func TestBackendE5ActionBoundsRemainBeforeStagePolicy(t *testing.T) {
	driver := new(counter)
	selected := selectedFixture(t, "fixture", []BackendService{serviceFixture("fixture", SwayBackend, driver)})
	for _, count := range []int{0, 1, MaxActions, MaxActions + 1} {
		actions := make([]string, count)
		for i := range actions {
			actions[i] = fixtureActions()[0]
		}
		err := invokeSelected(t, selected, ToolExecute, executeFixture(actions...), SchemaVersion)
		want := PermissionDenied
		if count == 0 || count > MaxActions {
			want = InvalidRequest
		}
		if err == nil || err.Code != want || err.Dispatched != NotDispatched || driver.calls != 0 {
			t.Fatal(count, err, driver.calls)
		}
	}
}

func TestBackendE6SupportAndAuthorizationStayDistinct(t *testing.T) {
	for _, row := range []struct {
		grant CapabilityGrant
		want  CapabilityReason
		code  ErrorCode
	}{
		{CapabilityGrant{Supported: true}, CapabilityDenied, PermissionDenied},
		{CapabilityGrant{}, CapabilityUnsupported, Unsupported},
		{CapabilityGrant{Authorized: true}, CapabilityUnsupported, Unsupported},
		{CapabilityGrant{Supported: true, Authorized: true}, CapabilityAvailable, PermissionDenied},
	} {
		driver := new(counter)
		service := serviceFixture("fixture", SwayBackend, driver)
		service.Grants.WindowCapture = row.grant
		selected := selectedFixture(t, "fixture", []BackendService{service})
		report := selected.Report().WindowCapture
		if report.Supported != row.grant.Supported || report.Authorized != row.grant.Authorized || report.Reason != row.want {
			t.Fatal(report)
		}
		err := invokeSelected(t, selected, ToolObserve, `{"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"screenshot":true}}`, SchemaVersion)
		if err == nil || err.Code != row.code || driver.calls != 0 {
			t.Fatal(err, driver.calls)
		}
	}
}

func TestBackendRejectsInvalidAndDuplicateInventory(t *testing.T) {
	gate, _ := stageFixture(t)
	for _, services := range [][]BackendService{
		{serviceFixture("same", SwayBackend, new(counter)), serviceFixture("same", X11Backend, new(counter))},
		{serviceFixture("invalid/path", SwayBackend, new(counter))},
		{serviceFixture("fixture", BackendKind("unknown"), new(counter))},
	} {
		if _, err := SelectBackend(t.Context(), gate, "fixture", services); err == nil || err.Code != InvalidRequest {
			t.Fatal(err)
		}
	}
	for _, id := range []string{"", "../fixture", strings.Repeat("x", 129)} {
		if _, err := SelectBackend(t.Context(), gate, id, nil); err == nil {
			t.Fatal("invalid selected ID accepted")
		}
	}
	for _, test := range []struct {
		name string
		ctx  context.Context
		gate *StageGate
	}{
		{name: "nil context", gate: gate},
		{name: "nil stage gate", ctx: t.Context()},
	} {
		t.Run(test.name, func(t *testing.T) {
			if _, err := SelectBackend(test.ctx, test.gate, "fixture", nil); err == nil || err.Code != InvalidRequest {
				t.Fatal("invalid backend selection accepted", err)
			}
		})
	}
}

func TestBackendUnavailableAndMissingDriverAreFalsy(t *testing.T) {
	var typedNil *counter
	for _, row := range []struct {
		available bool
		driver    Backend
	}{{false, new(counter)}, {true, nil}, {true, typedNil}} {
		service := serviceFixture("fixture", WindowsBackend, row.driver)
		service.Available = row.available
		selected := selectedFixture(t, "fixture", []BackendService{service})
		if selected.Report().Available || selected.Report().Input.Reason != CapabilityUnavailable {
			t.Fatal(selected.Report())
		}
		if err := invokeSelected(t, selected, ToolSession, `{"operation":"status","session_id":"ses_fixture"}`, SchemaVersion); err == nil || err.Code != Unsupported {
			t.Fatal(err)
		}
		if _, err := selected.Call(nil); err == nil || err.Code != InvalidRequest {
			t.Fatal(err)
		}
	}
}
