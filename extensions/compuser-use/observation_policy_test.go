package computeruse

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"testing"
	"time"
)

func observationFixture(t *testing.T, include string, now time.Time) *ValidatedCall {
	t.Helper()
	request, err := Parse(ToolObserve, []byte(`{"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":`+include+`}`))
	if err != nil {
		t.Fatal(err)
	}
	call, err := Validate(request, SchemaVersion, now, now)
	if err != nil {
		t.Fatal(err)
	}
	return call
}

func readGuard(t *testing.T) (*Guard, *Controller) {
	t.Helper()
	g, c, err := NewGuard(true, 1000, "ses_fixture", 1, []string{"fixture.editor"})
	if err != nil {
		t.Fatal(err)
	}
	return g, c
}

func TestObservationE1ReadOnlyAndForgedConsentNeverAuthorizeCapture(t *testing.T) {
	now := time.Now()
	g, _ := readGuard(t)
	for _, include := range []string{`{}`, `{"screenshot":true}`, `{"accessibility":true}`, `{"screenshot":true,"accessibility":true}`} {
		call := observationFixture(t, include, now)
		calls := 0
		_, err := g.Observe(call, evidence(), now, func() (any, *EngineError) { calls++; return nil, nil })
		if err == nil || err.Code != ApprovalRequired || calls != 0 || g.Access() != ReadOnly {
			t.Fatal(err, calls)
		}
	}
	_, foreign := readGuard(t)
	call := observationFixture(t, `{"screenshot":true}`, now)
	for _, controller := range []*Controller{nil, {}, foreign} {
		if err := g.ApproveObservation(controller, call, evidence(), now, now.Add(time.Second)); err == nil || err.Code != PermissionDenied {
			t.Fatal("untrusted observation approval accepted", err)
		}
	}
	if err := json.Unmarshal([]byte(`{"approved":true,"access":"read_write"}`), g); err == nil || g.Access() != ReadOnly {
		t.Fatal("restored state changed guard authority", err)
	}
}

func TestObservationE2OneUseAndExactBindings(t *testing.T) {
	now := time.Now()
	for _, change := range []string{"unchanged", "expired", "owner", "session", "generation", "window", "app", "state", "payload", "unverified", "unsupported", "deadline"} {
		t.Run(change, func(t *testing.T) {
			g, c := readGuard(t)
			call := observationFixture(t, `{"screenshot":true}`, now)
			target := evidence()
			if err := g.ApproveObservation(c, call, target, now, now.Add(time.Second)); err != nil {
				t.Fatal(err)
			}
			current := now
			switch change {
			case "expired":
				current = now.Add(time.Second)
			case "owner":
				target.Owner++
			case "session":
				target.SessionID = "ses_other"
			case "generation":
				target.Generation++
			case "window":
				target.WindowID = "win_other"
			case "app":
				target.AppID = "fixture.other"
			case "state":
				target.StateDigest[0]++
			case "payload":
				call = observationFixture(t, `{"accessibility":true}`, now)
			case "unverified":
				target.Verified = false
			case "unsupported":
				target.CapabilitySupported = false
			case "deadline":
				current = call.Deadline()
			}
			calls := 0
			operation := func() (any, *EngineError) { calls++; return "fixture", nil }
			_, err := g.Observe(call, target, current, operation)
			if change == "unchanged" {
				if err != nil || calls != 1 {
					t.Fatal(err, calls)
				}
				if _, err := g.Observe(call, target, current, operation); err == nil || calls != 1 {
					t.Fatal("observation approval replayed", err, calls)
				}
			} else if err == nil || calls != 0 {
				t.Fatal(change, err, calls)
			}
		})
	}
}

func TestObservationE3ExactConsentCannotBypassStageDenial(t *testing.T) {
	now := time.Now()
	g, c := readGuard(t)
	call := observationFixture(t, `{"screenshot":true}`, now)
	if err := g.ApproveObservation(c, call, evidence(), now, now.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	driver := new(counter)
	selected := selectedFixture(t, "fixture", []BackendService{serviceFixture("fixture", SwayBackend, driver)})
	_, err := g.Observe(call, evidence(), now, func() (any, *EngineError) { return selected.Call(call) })
	if err == nil || err.Code != PermissionDenied || driver.calls != 0 {
		t.Fatal(err, driver.calls)
	}
}

func TestObservationE4ProtectedAndDisabledTargetsAreDenied(t *testing.T) {
	now := time.Now()
	for _, class := range []TargetClass{Sensitive, LockScreen, Elevation} {
		g, c := readGuard(t)
		target := evidence()
		target.Class = class
		if err := g.ApproveObservation(c, observationFixture(t, `{"screenshot":true}`, now), target, now, now.Add(time.Second)); err == nil || err.Code != PermissionDenied {
			t.Fatal(class, err)
		}
	}
	g, c, err := NewGuard(false, 1000, "ses_fixture", 1, []string{"fixture.editor"})
	if err != nil {
		t.Fatal(err)
	}
	if len(g.Discover()) != 0 || g.ApproveObservation(c, observationFixture(t, `{"accessibility":true}`, now), evidence(), now, now.Add(time.Second)) == nil {
		t.Fatal("disabled guard authorized observation")
	}
}

func TestObservationE5UnavailableRouteNeverCallsAnotherDriver(t *testing.T) {
	now := time.Now()
	g, c := readGuard(t)
	call := observationFixture(t, `{"accessibility":true}`, now)
	if err := g.ApproveObservation(c, call, evidence(), now, now.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	alternative := new(counter)
	selected := selectedFixture(t, "missing", []BackendService{serviceFixture("other", SwayBackend, alternative)})
	_, err := g.Observe(call, evidence(), now, func() (any, *EngineError) { return selected.Call(call) })
	if err == nil || err.Code != Unsupported || alternative.calls != 0 {
		t.Fatal(err, alternative.calls)
	}
}

func TestObservationE6ReadConsentNeverGrantsTerminalInput(t *testing.T) {
	now := time.Now()
	g, c, err := NewGuard(true, 1000, "ses_fixture", 1, []string{"fixture.terminal"})
	if err != nil {
		t.Fatal(err)
	}
	target := evidence()
	target.AppID = "fixture.terminal"
	call := observationFixture(t, `{"accessibility":true}`, now)
	if err := g.ApproveObservation(c, call, target, now, now.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	if _, err := g.Observe(call, target, now, func() (any, *EngineError) { return "fixture", nil }); err != nil {
		t.Fatal(err)
	}
	calls := 0
	_, err = g.Execute(policyCall(t, `{"type":"type_text","text":"synthetic terminal input","require_focus":true}`, now), target, now, func() (any, *EngineError) { calls++; return nil, nil })
	if err == nil || err.Code != PermissionDenied || calls != 0 || g.Access() != ReadOnly {
		t.Fatal(err, calls)
	}
}

func TestObservationRestartAccessChangeAndFailureConsumeApproval(t *testing.T) {
	now := time.Now()
	for _, change := range []string{"restart", "access", "failure", "panic"} {
		g, c := readGuard(t)
		call := observationFixture(t, `{"screenshot":true}`, now)
		if err := g.ApproveObservation(c, call, evidence(), now, now.Add(time.Second)); err != nil {
			t.Fatal(err)
		}
		switch change {
		case "restart":
			if err := g.Restart(c, 2); err != nil {
				t.Fatal(err)
			}
		case "access":
			if err := g.SetAccess(c, ReadOnly, false); err != nil {
				t.Fatal(err)
			}
		case "failure":
			_, _ = g.Observe(call, evidence(), now, func() (any, *EngineError) { return nil, Rejected(Internal) })
		case "panic":
			func() {
				defer func() {
					if recover() == nil {
						t.Fatal("callback panic swallowed")
					}
				}()
				_, _ = g.Observe(call, evidence(), now, func() (any, *EngineError) { panic("fixture") })
			}()
		}
		if _, err := g.Observe(call, evidence(), now, func() (any, *EngineError) { t.Fatal("old approval dispatched"); return nil, nil }); err == nil {
			t.Fatal("old observation approval accepted")
		}
	}
}

func TestObservationInvalidExpiryRequestsAndExportRemainSeparate(t *testing.T) {
	now := time.Now()
	g, c := readGuard(t)
	call := observationFixture(t, `{"screenshot":true}`, now)
	for _, expires := range []time.Time{now, now.Add(-time.Second), now.Add(31 * time.Second), call.Deadline().Add(time.Nanosecond)} {
		if err := g.ApproveObservation(c, call, evidence(), now, expires); err == nil {
			t.Fatal("invalid observation expiry accepted")
		}
	}
	if g.ApproveObservation(c, nil, evidence(), now, now.Add(time.Second)) == nil {
		t.Fatal("nil observation accepted")
	}
	if g.ApproveObservation(c, policyCall(t, fixtureActions()[0], now), evidence(), now, now.Add(time.Second)) == nil {
		t.Fatal("execute request accepted as observation")
	}
	if _, err := g.Observe(call, evidence(), now, nil); err == nil {
		t.Fatal("nil callback accepted")
	}
	if err := (CapturePolicy{LocalCapture: true}).Check(call, true); err == nil || err.Code != PermissionDenied {
		t.Fatal("local observation implied remote image export", err)
	}
	request := jsontext.Value(`{"operation":"list_windows","session_id":"ses_fixture"}`)
	parsed, err := Parse(ToolObserve, request)
	if err != nil {
		t.Fatal(err)
	}
	list, err := Validate(parsed, SchemaVersion, now, now)
	if err != nil {
		t.Fatal(err)
	}
	if g.ApproveObservation(c, list, evidence(), now, now.Add(time.Second)) == nil {
		t.Fatal("unscoped window inventory accepted as exact state consent")
	}
}
