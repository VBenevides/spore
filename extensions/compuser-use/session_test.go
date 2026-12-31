package computeruse

import (
	"context"
	"encoding/json/v2"
	"strings"
	"testing"
	"time"
)

func sessionFixture(t *testing.T, enabled bool) (*SessionWorker, *Controller) {
	t.Helper()
	worker, controller, err := NewSessionWorker(t.Context(), 1000, enabled, BackendReport{ID: "private", Kind: SwayBackend})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = worker.Close() })
	return worker, controller
}

func sessionControlFixture(t *testing.T, worker *SessionWorker, operation, id string) (*SessionStatus, *EngineError) {
	t.Helper()
	raw, err := json.Marshal(SessionControl{Operation: operation, SessionID: id})
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	value, callErr := InvokeJSON(worker, ToolSession, raw, SchemaVersion, now, now)
	if callErr != nil {
		return nil, callErr
	}
	var status SessionStatus
	if operation != "capabilities" && json.Unmarshal(value, &status) != nil {
		t.Fatal("invalid session status")
	}
	return &status, nil
}

func TestSessionE1EmptyAndSingleObservationStatus(t *testing.T) {
	worker, controller := sessionFixture(t, true)
	initial := worker.Status()
	if initial.LastObservationID != nil || initial.Session.State != Created || initial.Session.Access != ReadOnly || initial.Backend.Available {
		t.Fatal(initial)
	}
	window, err := worker.IssueReference(controller, KindWindow)
	if err != nil {
		t.Fatal(err)
	}
	observation, err := worker.IssueReference(controller, KindObservation)
	if err != nil {
		t.Fatal(err)
	}
	if err := worker.RecordObservation(controller, Observation{ID: observation, SessionID: initial.Session.ID, Generation: initial.Session.Generation, WindowID: window, Warnings: []string{"SYNTHETIC_PRIVATE_WARNING"}}); err != nil {
		t.Fatal(err)
	}
	for range 2 {
		status, err := sessionControlFixture(t, worker, "status", initial.Session.ID)
		if err != nil || status.LastObservationID == nil || *status.LastObservationID != observation || status.Session.ID != initial.Session.ID {
			t.Fatal(status, err)
		}
		*status.LastObservationID = "changed"
	}
	encoded, marshalErr := json.Marshal(worker.Status())
	if marshalErr != nil || strings.Contains(string(encoded), "SYNTHETIC_PRIVATE_WARNING") {
		t.Fatal("observation payload entered status", marshalErr)
	}
}

func TestSessionE2RepeatedCloseAndCancelRejectNewOperations(t *testing.T) {
	for _, operation := range []string{"close", "cancel"} {
		worker, controller := sessionFixture(t, true)
		id := worker.Status().Session.ID
		for range 2 {
			status, err := sessionControlFixture(t, worker, operation, id)
			if err != nil || status.Session.State != Closed || status.Session.Access != ReadOnly {
				t.Fatal(status, err)
			}
		}
		if worker.Context().Err() == nil {
			t.Fatal("close did not cancel session lifetime")
		}
		if _, err := worker.IssueReference(controller, KindWindow); err == nil {
			t.Fatal("closed session issued a new reference")
		}
		if err := worker.Close(); err != nil {
			t.Fatal(err)
		}
	}
}

func TestSessionE3FailureInvalidatesGenerationWithoutAutomaticRestart(t *testing.T) {
	worker, controller := sessionFixture(t, true)
	before := worker.Status()
	frame, err := worker.IssueReference(controller, KindFrame)
	if err != nil || !worker.OwnsReference(KindFrame, frame, before.Session.Generation) {
		t.Fatal(err)
	}
	if err := worker.Invalidate(controller); err != nil {
		t.Fatal(err)
	}
	after := worker.Status()
	if after.Session.State != Failed || after.Session.Generation <= before.Session.Generation || after.LastObservationID != nil || worker.OwnsReference(KindFrame, frame, after.Session.Generation) || worker.OwnsReference(KindFrame, frame, before.Session.Generation) {
		t.Fatal(after)
	}
	if _, err := worker.IssueReference(controller, KindFrame); err == nil {
		t.Fatal("failed worker silently restarted")
	}
	if err := worker.Invalidate(controller); err != nil || worker.Status().Session.Generation != after.Session.Generation {
		t.Fatal("repeated failure changed the terminal generation", err)
	}
}

func TestSessionE4ExpiredRequestAndCancelledLifetimeFailClosed(t *testing.T) {
	worker, _ := sessionFixture(t, true)
	old := time.Now().Add(-time.Minute)
	raw, err := json.Marshal(SessionControl{Operation: "status", SessionID: worker.Status().Session.ID})
	if err != nil {
		t.Fatal(err)
	}
	request, parseErr := Parse(ToolSession, raw)
	if parseErr != nil {
		t.Fatal(parseErr)
	}
	call, parseErr := Validate(request, SchemaVersion, old, old)
	if parseErr != nil {
		t.Fatal(parseErr)
	}
	if _, err := worker.Call(call); err == nil || err.Code != Timeout {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	owned, controller, createErr := NewSessionWorker(ctx, 1000, true, BackendReport{ID: "private", Kind: X11Backend})
	if createErr != nil {
		t.Fatal(createErr)
	}
	t.Cleanup(func() { _ = owned.Close() })
	cancel()
	if owned.Status().Session.State != Closed {
		t.Fatal("cancelled lifetime remained active")
	}
	if _, err := owned.IssueReference(controller, KindWindow); err == nil {
		t.Fatal("cancelled lifetime issued handles")
	}
}

func TestSessionE5OwnerAndRetainedReferencesRemainSeparate(t *testing.T) {
	first, controller := sessionFixture(t, true)
	second, foreign := sessionFixture(t, true)
	one, two := first.Status(), second.Status()
	if one.Session.ID == two.Session.ID {
		t.Fatal("sessions shared an identity")
	}
	window, err := first.IssueReference(controller, KindWindow)
	if err != nil {
		t.Fatal(err)
	}
	if second.OwnsReference(KindWindow, window, two.Session.Generation) || first.OwnsReference(KindFrame, window, one.Session.Generation) || first.OwnsReference(KindWindow, window, 0) {
		t.Fatal("reference scope changed")
	}
	if _, err := sessionControlFixture(t, second, "status", one.Session.ID); err == nil || err.Code != PermissionDenied {
		t.Fatal(err)
	}
	if _, err := first.IssueReference(foreign, KindWindow); err == nil {
		t.Fatal("foreign controller issued a reference")
	}
	if err := first.Invalidate(foreign); err == nil {
		t.Fatal("foreign controller invalidated a session")
	}
	if err := json.Unmarshal([]byte(`{"enabled":true,"access":"read_write"}`), first); err == nil {
		t.Fatal("saved state restored session authority")
	}
}

func TestSessionDisabledWorkerAndLiveRequestsNeverDispatch(t *testing.T) {
	worker, _ := sessionFixture(t, false)
	if _, err := sessionControlFixture(t, worker, "status", worker.Status().Session.ID); err == nil || err.Code != PermissionDenied {
		t.Fatal(err)
	}
	enabled, _ := sessionFixture(t, true)
	now := time.Now()
	for _, fixture := range []struct {
		tool Tool
		raw  string
	}{
		{ToolSession, `{"operation":"open","mode":"desktop","requested_access":"read_write"}`},
		{ToolObserve, `{"operation":"list_windows","session_id":"` + enabled.Status().Session.ID + `"}`},
		{ToolExecute, executeFixture(fixtureActions()[0])},
	} {
		if _, err := InvokeJSON(enabled, fixture.tool, []byte(fixture.raw), SchemaVersion, now, now); err == nil || err.Code != PermissionDenied || err.Dispatched != NotDispatched {
			t.Fatal(err)
		}
	}
	if _, err := enabled.Call(nil); err == nil {
		t.Fatal("nil request accepted")
	}
}

func TestSessionHandleLimitsAndMalformedObservation(t *testing.T) {
	worker, controller := sessionFixture(t, true)
	for range MaxSessionHandles {
		if _, err := worker.IssueReference(controller, KindWindow); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := worker.IssueReference(controller, KindWindow); err == nil {
		t.Fatal("handle limit exceeded")
	}
	if err := worker.RecordObservation(controller, Observation{}); err == nil {
		t.Fatal("missing observation identity accepted")
	}
	for _, kind := range []Kind{KindSession, Kind("unknown")} {
		other, c := sessionFixture(t, true)
		if _, err := other.IssueReference(c, kind); err == nil {
			t.Fatal("invalid reference kind accepted")
		}
	}
	for _, test := range []struct {
		name   string
		ctx    context.Context
		report BackendReport
	}{
		{name: "nil lifetime", report: BackendReport{ID: "private"}},
		{name: "missing backend ID", ctx: t.Context()},
		{name: "invalid backend ID", ctx: t.Context(), report: BackendReport{ID: "bad/path"}},
		{name: "unknown backend kind", ctx: t.Context(), report: BackendReport{ID: "private", Kind: BackendKind("unknown")}},
		{name: "available backend without kind", ctx: t.Context(), report: BackendReport{ID: "private", Available: true}},
	} {
		t.Run(test.name, func(t *testing.T) {
			if worker, _, err := NewSessionWorker(test.ctx, 1000, true, test.report); err == nil {
				if err := worker.Close(); err != nil {
					t.Error(err)
				}
				t.Fatal("invalid session configuration accepted")
			} else if err.Code != InvalidRequest {
				t.Fatal(err)
			}
		})
	}
}
