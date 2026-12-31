package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"testing"
	"time"
)

func seatFixture(t *testing.T) (*SeatBroker, *SeatController) {
	t.Helper()
	broker, controller, err := NewSeatBroker([]string{"private0", "private1"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		for _, seat := range []string{"private0", "private1"} {
			lease, _, _ := broker.Stop(controller, seat)
			if lease != nil {
				_ = lease.EndInput(false)
				_ = broker.ConfirmReleased(controller, lease, true)
			}
		}
	})
	return broker, controller
}

func seatScope(owner string) InputLease {
	return InputLease{Owner: owner, SessionID: "ses_" + owner, Generation: 1, Seat: "private0"}
}

func acquireSeat(t *testing.T, broker *SeatBroker, controller *SeatController, now time.Time) *SeatLease {
	t.Helper()
	lease, err := broker.Acquire(t.Context(), controller, seatScope("fixture"), now, now.Add(30*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	return lease
}

func TestSeatE1AndE7ConcurrentOwnersHaveOneWinner(t *testing.T) {
	for _, owners := range [][2]string{{"client_a", "client_b"}, {"wsl_distro_a", "wsl_distro_b"}} {
		broker, controller := seatFixture(t)
		now := time.Now()
		start := make(chan struct{})
		type result struct {
			lease *SeatLease
			err   *EngineError
		}
		results := make(chan result, 2)
		for _, owner := range owners {
			go func() {
				<-start
				lease, err := broker.Acquire(t.Context(), controller, seatScope(owner), now, now.Add(30*time.Second))
				results <- result{lease, err}
			}()
		}
		close(start)
		winners := 0
		for range 2 {
			got := <-results
			if got.err == nil {
				winners++
				if got.lease == nil {
					t.Fatal("winning claim has no retained handle")
				}
			} else if got.err.Code != InputBusy {
				t.Fatal(got.err)
			}
		}
		if winners != 1 {
			t.Fatal(winners)
		}
	}
}

func TestSeatE2StopPreservesTrackedReleaseAndRejectsLaterActions(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	if err := lease.BeginInput(now); err != nil {
		t.Fatal(err)
	}
	if err := lease.TrackKey("Control", true, now); err != nil {
		t.Fatal(err)
	}
	if err := lease.TrackButton(Left, true, now); err != nil {
		t.Fatal(err)
	}
	stopped, held, err := broker.Stop(controller, "private0")
	if err != nil || stopped != lease || len(held.Keys) != 1 || held.Keys[0] != "Control" || len(held.Buttons) != 1 || held.Buttons[0] != Left {
		t.Fatal(held, err)
	}
	if lease.Context().Err() == nil {
		t.Fatal("stop did not cancel the lease")
	}
	if lease.TrackKey("Shift", true, now) == nil || lease.BeginInput(now) == nil {
		t.Fatal("later input remained valid")
	}
	held.Keys[0] = "changed"
	_, again, err := broker.Stop(controller, "private0")
	if err != nil || again.Keys[0] != "Control" {
		t.Fatal("cleanup snapshot changed retained keys", err)
	}
	if err := broker.ConfirmReleased(controller, lease, true); err == nil || err.Code != InputBusy {
		t.Fatal("cleanup ignored an active operation", err)
	}
	if err := lease.EndInput(true); err != nil {
		t.Fatal(err)
	}
	if err := broker.ConfirmReleased(controller, lease, true); err != nil {
		t.Fatal(err)
	}
	if err := lease.BeginInput(now); err == nil {
		t.Fatal("old lease survived cleanup")
	}
	acquireSeat(t, broker, controller, now)
}

func TestSeatE3ExpiryAndWorkerCancellationInvalidateOwnership(t *testing.T) {
	for _, failure := range []string{"expiry", "worker_cancel"} {
		now := time.Now()
		broker, controller := seatFixture(t)
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		lease, err := broker.Acquire(ctx, controller, seatScope("fixture"), now, now.Add(time.Second))
		if err != nil {
			t.Fatal(err)
		}
		if err := lease.BeginInput(now); err != nil {
			t.Fatal(err)
		}
		if err := lease.TrackButton(Right, true, now); err != nil {
			t.Fatal(err)
		}
		current := now
		if failure == "expiry" {
			current = now.Add(time.Second)
		} else {
			cancel()
		}
		if err := lease.BeginInput(current); err == nil {
			t.Fatal("expired or cancelled owner remained valid")
		}
		if _, err := broker.Acquire(t.Context(), controller, seatScope("other"), current, current.Add(time.Second)); err == nil || err.Code != InputBusy {
			t.Fatal("held input was reclaimed without cleanup", err)
		}
		if err := lease.EndInput(false); err != nil {
			t.Fatal(err)
		}
		stopped, _, err := broker.Stop(controller, "private0")
		if err != nil || stopped != lease {
			t.Fatal(err)
		}
		if err := broker.ConfirmReleased(controller, lease, true); err != nil {
			t.Fatal(err)
		}
		if _, err := broker.Acquire(t.Context(), controller, seatScope("other"), current, current.Add(time.Second)); err != nil {
			t.Fatal(err)
		}
	}
}

func TestSeatE4UncertainInputAndFailedReleaseKeepSeatQuarantined(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	if err := lease.BeginInput(now); err != nil {
		t.Fatal(err)
	}
	if err := lease.EndInput(false); err != nil {
		t.Fatal(err)
	}
	if err := broker.ConfirmReleased(controller, lease, false); err == nil || err.Code != OutcomeUnknown {
		t.Fatal(err)
	}
	if _, err := broker.Acquire(t.Context(), controller, seatScope("other"), now, now.Add(time.Second)); err == nil || err.Code != InputBusy {
		t.Fatal(err)
	}
	if lease.BeginInput(now) == nil {
		t.Fatal("uncertain operation retained input permission")
	}
	if err := broker.ConfirmReleased(controller, lease, true); err != nil {
		t.Fatal(err)
	}
	if _, err := broker.Acquire(t.Context(), controller, seatScope("other"), now, now.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
}

func TestSeatE5IndependentStopDoesNotWaitForStalledOperation(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	if err := lease.BeginInput(now); err != nil {
		t.Fatal(err)
	}
	stalled := make(chan struct{})
	finished := make(chan *EngineError, 1)
	defer func() {
		close(stalled)
		select {
		case err := <-finished:
			if err != nil {
				t.Error(err)
			}
		case <-time.After(5 * time.Second):
			t.Error("synthetic worker did not finish")
		}
	}()
	go func() { <-stalled; finished <- lease.EndInput(false) }()
	stopped := make(chan *EngineError, 1)
	go func() { _, _, err := broker.Stop(controller, "private0"); stopped <- err }()
	select {
	case err := <-stopped:
		if err != nil || lease.Context().Err() == nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("stop waited for an active operation")
	}
	if err := broker.ConfirmReleased(controller, lease, true); err == nil || err.Code != InputBusy {
		t.Fatal(err)
	}
}

func TestSeatE6InterventionStopDoesNotReclaimFocusOrOwnership(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	if _, _, err := broker.Stop(controller, "private0"); err != nil {
		t.Fatal(err)
	}
	if lease.BeginInput(now) == nil {
		t.Fatal("stopped owner silently resumed")
	}
	if err := broker.ConfirmReleased(controller, lease, true); err != nil {
		t.Fatal(err)
	}
	gate, _ := stageFixture(t)
	calls := 0
	if _, err := gate.Run(t.Context(), DesktopInputEffect, func(context.Context) (jsontext.Value, *EngineError) { calls++; return nil, nil }); err == nil || calls != 0 {
		t.Fatal("seat metadata bypassed code-only stage", err)
	}
}

func TestSeatRecordsCopiesAndSeparateSeatsConferNoAuthority(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	copy := *lease
	if copy.BeginInput(now) == nil {
		t.Fatal("copied handle acquired ownership")
	}
	record := lease.Record()
	record.Owner = "other"
	if lease.Record().Owner != "fixture" {
		t.Fatal("record copy changed ownership")
	}
	if err := json.Unmarshal([]byte(`{"owner":"other","approved":true}`), lease); err == nil {
		t.Fatal("JSON restored lease authority")
	}
	if err := json.Unmarshal([]byte(`{"seats":["operator"]}`), broker); err == nil {
		t.Fatal("JSON restored broker authority")
	}
	second := seatScope("other")
	second.Seat = "private1"
	if _, err := broker.Acquire(t.Context(), controller, second, now, now.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	if err := lease.BeginInput(now); err != nil {
		t.Fatal(err)
	}
	if err := lease.BeginInput(now); err == nil || err.Code != InputBusy {
		t.Fatal("overlapping operations shared a lease", err)
	}
	if err := lease.EndInput(true); err != nil {
		t.Fatal(err)
	}
}

func TestSeatHeldInputBoundsAndConfirmedReleases(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	lease := acquireSeat(t, broker, controller, now)
	if lease.TrackKey("a", true, now) == nil {
		t.Fatal("key tracked outside an operation")
	}
	if err := lease.BeginInput(now); err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"a", "b", "c", "d", "e", "f", "g", "h", "h"} {
		if err := lease.TrackKey(key, true, now); err != nil {
			t.Fatal(err)
		}
	}
	if lease.TrackKey("i", true, now) == nil || lease.TrackKey("", true, now) == nil || lease.TrackButton(Button("other"), true, now) == nil {
		t.Fatal("invalid held input accepted")
	}
	if err := lease.TrackKey("a", false, now); err != nil {
		t.Fatal(err)
	}
	if err := lease.TrackKey("i", true, now); err != nil {
		t.Fatal(err)
	}
	for _, button := range []Button{Left, Middle, Right} {
		if err := lease.TrackButton(button, true, now); err != nil {
			t.Fatal(err)
		}
		if err := lease.TrackButton(button, false, now); err != nil {
			t.Fatal(err)
		}
	}
	_, held, err := broker.Stop(controller, "private0")
	if err != nil || len(held.Keys) != 8 || len(held.Buttons) != 0 {
		t.Fatal(held, err)
	}
	if err := lease.EndInput(true); err != nil {
		t.Fatal(err)
	}
}

func TestSeatInvalidScopesControllersAndEmptyRegistry(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	_, foreign := seatFixture(t)
	for _, c := range []*SeatController{nil, {}, foreign} {
		if _, err := broker.Acquire(t.Context(), c, seatScope("fixture"), now, now.Add(time.Second)); err == nil {
			t.Fatal("foreign acquisition accepted")
		}
		if _, _, err := broker.Stop(c, "private0"); err == nil {
			t.Fatal("foreign stop accepted")
		}
	}
	for _, seats := range [][]string{{""}, {"../operator"}, {"same", "same"}} {
		if _, _, err := NewSeatBroker(seats); err == nil {
			t.Fatal("invalid seat registry accepted")
		}
	}
	for _, mutate := range []func(*InputLease){
		func(v *InputLease) { v.Owner = "" }, func(v *InputLease) { v.SessionID = "" }, func(v *InputLease) { v.Generation = 0 },
		func(v *InputLease) { v.Seat = "" }, func(v *InputLease) { v.ID = "forged" }, func(v *InputLease) { v.ExpiresAtMS = 1 },
	} {
		scope := seatScope("fixture")
		mutate(&scope)
		if _, err := broker.Acquire(t.Context(), controller, scope, now, now.Add(time.Second)); err == nil {
			t.Fatal("invalid lease scope accepted")
		}
	}
	for _, expires := range []time.Time{now, now.Add(-time.Second), now.Add(30*time.Second + time.Nanosecond)} {
		if _, err := broker.Acquire(t.Context(), controller, seatScope("fixture"), now, expires); err == nil {
			t.Fatal("invalid lease expiry accepted")
		}
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	for _, test := range []struct {
		name string
		ctx  context.Context
		code ErrorCode
	}{
		{name: "nil context", code: InvalidRequest},
		{name: "cancelled context", ctx: ctx, code: Cancelled},
	} {
		t.Run(test.name, func(t *testing.T) {
			if _, err := broker.Acquire(test.ctx, controller, seatScope("fixture"), now, now.Add(time.Second)); err == nil || err.Code != test.code {
				t.Fatal("invalid context accepted", err)
			}
		})
	}
	empty, c, err := NewSeatBroker(nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := empty.Acquire(t.Context(), c, seatScope("fixture"), now, now.Add(time.Second)); err == nil || err.Code != Unsupported {
		t.Fatal(err)
	}
	if err := new(SeatLease).BeginInput(now); err == nil {
		t.Fatal("zero lease authorized input")
	}
	if _, err := new(SeatBroker).Acquire(t.Context(), &SeatController{}, seatScope("fixture"), now, now.Add(time.Second)); err == nil {
		t.Fatal("zero broker authorized ownership")
	}
}

func TestSeatIdleExpiryIssuesNewIdentityWithoutReplayingInput(t *testing.T) {
	now := time.Now()
	broker, controller := seatFixture(t)
	old, err := broker.Acquire(t.Context(), controller, seatScope("fixture"), now, now.Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	current := now.Add(time.Second)
	next, err := broker.Acquire(t.Context(), controller, seatScope("other"), current, current.Add(time.Second))
	if err != nil || next == old || next.Record().ID == old.Record().ID || next.Record().Owner != "other" {
		t.Fatal(err)
	}
	if old.BeginInput(current) == nil || old.Context().Err() == nil {
		t.Fatal("expired idle handle remained active")
	}
	if err := broker.ConfirmReleased(controller, old, true); err == nil {
		t.Fatal("old cleanup changed the new owner's seat")
	}
	if err := next.BeginInput(current); err != nil {
		t.Fatal(err)
	}
	if err := next.EndInput(true); err != nil {
		t.Fatal(err)
	}
}
