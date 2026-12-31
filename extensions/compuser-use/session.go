package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strconv"
	"sync"
	"time"
)

const MaxSessionHandles = 256

// SessionStatus contains metadata only, never screenshots or application text.
type SessionStatus struct {
	Session           Session       `json:"session"`
	Backend           BackendReport `json:"backend"`
	LastObservationID *string       `json:"last_observation_id"`
}

// SessionWorker owns logical session state. It never launches a process or
// dispatches desktop operations. Private adapters and consent UI are not attached.
// Do not copy a SessionWorker.
type SessionWorker struct {
	mu         sync.Mutex
	session    Session
	backend    BackendReport
	epoch      *Epoch
	guard      *Guard
	controller *Controller
	owner      uint32
	ctx        context.Context
	cancel     context.CancelFunc
	handles    map[string]Kind
	last       string
}

func (*SessionWorker) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

func NewSessionWorker(ctx context.Context, owner uint32, enabled bool, backend BackendReport) (*SessionWorker, *Controller, *EngineError) {
	if ctx == nil || !validID(backend.ID) || backend.Kind != "" && !backend.Kind.valid() || backend.Available && backend.Kind == "" {
		return nil, nil, Rejected(InvalidRequest)
	}
	if ctx.Err() != nil {
		return nil, nil, Rejected(Cancelled)
	}
	epoch, err := NewEpoch()
	if err != nil {
		return nil, nil, err
	}
	id, err := epoch.Issue(KindSession)
	if err != nil {
		return nil, nil, err
	}
	guard, controller, err := NewGuard(enabled, owner, id, epoch.Generation(), nil)
	if err != nil {
		return nil, nil, err
	}
	active, cancel := context.WithCancel(ctx)
	worker := &SessionWorker{
		session: Session{ID: id, Generation: epoch.Generation(), Owner: strconv.FormatUint(uint64(owner), 10), Mode: Desktop, Access: ReadOnly, State: Created},
		backend: backend, epoch: epoch, guard: guard, controller: &Controller{seal: controller.seal}, owner: owner,
		ctx: active, cancel: cancel, handles: make(map[string]Kind),
	}
	return worker, controller, nil
}

func (w *SessionWorker) trusted(c *Controller) bool {
	w.guard.mu.Lock()
	defer w.guard.mu.Unlock()
	return w.guard.controller(c)
}

func (w *SessionWorker) finishLocked(state SessionState) *EngineError {
	if w.session.State == Closed || w.session.State == Failed {
		return nil
	}
	w.cancel()
	w.session.State = state
	w.session.Access = ReadOnly
	w.last = ""
	clear(w.handles)
	if err := w.epoch.Restart(); err != nil {
		return err
	}
	w.session.Generation = w.epoch.Generation()
	return w.guard.Restart(w.controller, w.session.Generation)
}

func (w *SessionWorker) refreshLocked() {
	if w.ctx.Err() != nil {
		_ = w.finishLocked(Closed)
	}
}

func (w *SessionWorker) statusLocked() SessionStatus {
	status := SessionStatus{Session: w.session, Backend: w.backend}
	if w.last != "" {
		id := w.last
		status.LastObservationID = &id
	}
	return status
}

func (w *SessionWorker) Status() SessionStatus {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.refreshLocked()
	return w.statusLocked()
}

func (w *SessionWorker) Context() context.Context { return w.ctx }

// IssueReference retains membership as well as the epoch prefix. It does not
// create an OS object or grant observation or input permission.
func (w *SessionWorker) IssueReference(c *Controller, kind Kind) (string, *EngineError) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.refreshLocked()
	if !w.trusted(c) || w.session.State == Closed || w.session.State == Failed {
		return "", Rejected(PermissionDenied)
	}
	if kind == KindSession || !kind.valid() || len(w.handles) >= MaxSessionHandles {
		return "", Rejected(InvalidRequest)
	}
	id, err := w.epoch.Issue(kind)
	if err == nil {
		w.handles[id] = kind
	}
	return id, err
}

func (w *SessionWorker) ownsLocked(kind Kind, id string, generation uint64) bool {
	return w.session.State != Closed && w.session.State != Failed && generation == w.session.Generation && w.handles[id] == kind && w.epoch.Accepts(kind, id)
}

func (w *SessionWorker) OwnsReference(kind Kind, id string, generation uint64) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.refreshLocked()
	return w.ownsLocked(kind, id, generation)
}

// RecordObservation retains only the approved observation's identity. It never
// stores or exports the observation's text, warnings, image data, or frame.
func (w *SessionWorker) RecordObservation(c *Controller, observation Observation) *EngineError {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.refreshLocked()
	if !w.trusted(c) {
		return Rejected(PermissionDenied)
	}
	if observation.SessionID != w.session.ID || !w.ownsLocked(KindObservation, observation.ID, observation.Generation) || !w.ownsLocked(KindWindow, observation.WindowID, observation.Generation) {
		return Rejected(TargetChanged)
	}
	w.last = observation.ID
	return nil
}

// Invalidate marks a worker or display failure. It clears references and cancels
// work without restarting a process, restoring consent, or replaying requests.
func (w *SessionWorker) Invalidate(c *Controller) *EngineError {
	w.mu.Lock()
	defer w.mu.Unlock()
	if !w.trusted(c) {
		return Rejected(PermissionDenied)
	}
	return w.finishLocked(Failed)
}

// Close is an independent, idempotent metadata stop, not physical cleanup proof.
func (w *SessionWorker) Close() *EngineError {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.finishLocked(Closed)
}

// Call serves owned session metadata only. Open, observation, and input remain
// denied even for an enabled worker or an available backend report.
func (w *SessionWorker) Call(call *ValidatedCall) (jsontext.Value, *EngineError) {
	if call == nil || call.deadline.IsZero() {
		return nil, Rejected(InvalidRequest)
	}
	if !time.Now().Before(call.deadline) {
		return nil, Rejected(Timeout)
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	w.refreshLocked()
	w.guard.mu.Lock()
	enabled := w.guard.enabled
	w.guard.mu.Unlock()
	if !enabled || call.request.tool != ToolSession {
		return nil, Rejected(PermissionDenied)
	}
	var control SessionControl
	if json.Unmarshal(call.request.arguments, &control) != nil || control.SessionID != w.session.ID {
		return nil, Rejected(PermissionDenied)
	}
	var value any
	switch control.Operation {
	case "status":
		value = w.statusLocked()
	case "capabilities":
		value = w.backend
	case "cancel", "close":
		if err := w.finishLocked(Closed); err != nil {
			return nil, err
		}
		value = w.statusLocked()
	default:
		return nil, Rejected(PermissionDenied)
	}
	encoded, err := json.Marshal(value)
	if err != nil {
		return nil, Rejected(Internal)
	}
	return encoded, nil
}
