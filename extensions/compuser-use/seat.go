package computeruse

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"maps"
	"slices"
	"sync"
	"time"
)

// SeatController is trusted host authority, never a model-facing credential.
type SeatController struct{ seal [32]byte }

type seatState struct {
	lease       *SeatLease
	quarantined bool
}

// SeatBroker coordinates metadata for explicitly registered private seats.
// It does not authorize or dispatch input. Drivers still need Guard and StageGate.
// All clients of one physical seat must use the same authoritative broker.
// Do not copy a SeatBroker.
type SeatBroker struct {
	mu    sync.Mutex
	seal  [32]byte
	seats map[string]*seatState
}

// HeldInput is a detached cleanup snapshot, not a record of typed text.
type HeldInput struct {
	Keys    []string
	Buttons []Button
}

// SeatLease is a retained host handle. Its public metadata confers no authority.
// Do not copy it. Record a press before attempting input, and clear it only after
// confirmed release. An uncertain completion must quarantine the seat.
type SeatLease struct {
	broker   *SeatBroker
	record   InputLease
	ctx      context.Context
	cancel   context.CancelFunc
	expires  time.Time
	stopped  bool
	inFlight bool
	keys     map[string]bool
	buttons  map[Button]bool
}

func (*SeatBroker) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }
func (*SeatLease) UnmarshalJSON([]byte) error  { return Rejected(PermissionDenied) }
func (*SeatLease) String() string              { return "SeatLease" }
func (*SeatLease) GoString() string            { return "SeatLease" }

func NewSeatBroker(seats []string) (*SeatBroker, *SeatController, *EngineError) {
	broker := &SeatBroker{seats: make(map[string]*seatState, len(seats))}
	for _, seat := range seats {
		if !validID(seat) || broker.seats[seat] != nil {
			return nil, nil, Rejected(InvalidRequest)
		}
		broker.seats[seat] = new(seatState)
	}
	if _, err := rand.Read(broker.seal[:]); err != nil {
		return nil, nil, Rejected(Internal)
	}
	return broker, &SeatController{seal: broker.seal}, nil
}

func (b *SeatBroker) controller(c *SeatController) bool {
	return b.seats != nil && c != nil && subtle.ConstantTimeCompare(b.seal[:], c.seal[:]) == 1
}

// Acquire issues an owner-bound lease for at most 30 seconds. Scope supplies only
// owner, session, generation, and seat. The broker issues the ID and expiry.
func (b *SeatBroker) Acquire(ctx context.Context, c *SeatController, scope InputLease, now, expires time.Time) (*SeatLease, *EngineError) {
	if ctx == nil || !validID(scope.Owner) || !validID(scope.SessionID) || !validID(scope.Seat) || scope.Generation == 0 || scope.ID != "" || scope.ExpiresAtMS != 0 || !now.Before(expires) || expires.After(now.Add(30*time.Second)) || expires.UnixMilli() <= 0 {
		return nil, Rejected(InvalidRequest)
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if !b.controller(c) {
		return nil, Rejected(PermissionDenied)
	}
	if ctx.Err() != nil {
		return nil, Rejected(Cancelled)
	}
	seat := b.seats[scope.Seat]
	if seat == nil {
		return nil, Rejected(Unsupported)
	}
	if old := seat.lease; old != nil && (old.ctx.Err() != nil || !now.Before(old.expires)) {
		old.stopped = true
		old.cancel()
		if !old.inFlight && len(old.keys) == 0 && len(old.buttons) == 0 && !seat.quarantined {
			seat.lease = nil
		}
	}
	if seat.lease != nil || seat.quarantined {
		return nil, Rejected(InputBusy)
	}
	id, err := nonce()
	if err != nil {
		return nil, err
	}
	scope.ID = "lease_" + id
	scope.ExpiresAtMS = uint64(expires.UnixMilli())
	active, cancel := context.WithDeadline(ctx, expires)
	lease := &SeatLease{broker: b, record: scope, ctx: active, cancel: cancel, expires: expires, keys: make(map[string]bool), buttons: make(map[Button]bool)}
	seat.lease = lease
	return lease, nil
}

func (l *SeatLease) Record() InputLease       { return l.record }
func (l *SeatLease) Context() context.Context { return l.ctx }

// current requires the broker lock. Serialized metadata and copied handles fail.
func (l *SeatLease) current() bool {
	seat := l.broker.seats[l.record.Seat]
	return seat != nil && seat.lease == l
}

func (l *SeatLease) check(now time.Time) *EngineError {
	if !l.current() || l.stopped || l.broker.seats[l.record.Seat].quarantined {
		return Rejected(PermissionDenied)
	}
	if !now.Before(l.expires) {
		l.stopped = true
		l.cancel()
		return Rejected(Timeout)
	}
	if l.ctx.Err() != nil {
		return Rejected(Cancelled)
	}
	return nil
}

// BeginInput reserves one operation. It does not perform or approve an effect.
func (l *SeatLease) BeginInput(now time.Time) *EngineError {
	if l == nil || l.broker == nil {
		return Rejected(PermissionDenied)
	}
	l.broker.mu.Lock()
	defer l.broker.mu.Unlock()
	if err := l.check(now); err != nil {
		return err
	}
	if l.inFlight {
		return Rejected(InputBusy)
	}
	l.inFlight = true
	return nil
}

func (l *SeatLease) TrackKey(key string, pressed bool, now time.Time) *EngineError {
	if l == nil || l.broker == nil || !validKey(key) {
		return Rejected(InvalidRequest)
	}
	l.broker.mu.Lock()
	defer l.broker.mu.Unlock()
	if err := l.check(now); err != nil {
		return err
	}
	if !l.inFlight || pressed && !l.keys[key] && len(l.keys) >= 8 {
		return Rejected(InvalidRequest)
	}
	if pressed {
		l.keys[key] = true
	} else {
		delete(l.keys, key)
	}
	return nil
}

func (l *SeatLease) TrackButton(button Button, pressed bool, now time.Time) *EngineError {
	if l == nil || l.broker == nil || button != Left && button != Middle && button != Right {
		return Rejected(InvalidRequest)
	}
	l.broker.mu.Lock()
	defer l.broker.mu.Unlock()
	if err := l.check(now); err != nil {
		return err
	}
	if !l.inFlight {
		return Rejected(InvalidRequest)
	}
	if pressed {
		l.buttons[button] = true
	} else {
		delete(l.buttons, button)
	}
	return nil
}

// EndInput records completion. Uncertainty blocks the seat until trusted cleanup.
func (l *SeatLease) EndInput(confirmed bool) *EngineError {
	if l == nil || l.broker == nil {
		return Rejected(PermissionDenied)
	}
	l.broker.mu.Lock()
	defer l.broker.mu.Unlock()
	if !l.current() || !l.inFlight {
		return Rejected(InvalidRequest)
	}
	l.inFlight = false
	if !confirmed {
		l.broker.seats[l.record.Seat].quarantined = true
		l.stopped = true
		l.cancel()
	}
	return nil
}

// Stop cancels ownership without waiting for an input callback or an audit sink.
// The host must attempt release through its approved private driver, then call
// ConfirmReleased. This method performs no release or physical input itself.
func (b *SeatBroker) Stop(c *SeatController, seatID string) (*SeatLease, HeldInput, *EngineError) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if !b.controller(c) {
		return nil, HeldInput{}, Rejected(PermissionDenied)
	}
	seat := b.seats[seatID]
	if seat == nil {
		return nil, HeldInput{}, Rejected(Unsupported)
	}
	lease := seat.lease
	if lease == nil {
		return nil, HeldInput{}, nil
	}
	lease.stopped = true
	lease.cancel()
	held := HeldInput{Keys: slices.Sorted(maps.Keys(lease.keys)), Buttons: slices.Sorted(maps.Keys(lease.buttons))}
	return lease, held, nil
}

// ConfirmReleased clears ownership only after the host confirms full cleanup.
// A negative result preserves quarantine. An active operation remains busy.
func (b *SeatBroker) ConfirmReleased(c *SeatController, lease *SeatLease, confirmed bool) *EngineError {
	b.mu.Lock()
	defer b.mu.Unlock()
	if !b.controller(c) || lease == nil || lease.broker != b || !lease.current() || !lease.stopped {
		return Rejected(PermissionDenied)
	}
	if lease.inFlight {
		return Rejected(InputBusy)
	}
	seat := b.seats[lease.record.Seat]
	if !confirmed {
		seat.quarantined = true
		return Rejected(OutcomeUnknown)
	}
	clear(lease.keys)
	clear(lease.buttons)
	seat.lease = nil
	seat.quarantined = false
	return nil
}
