package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"reflect"
	"sync"
)

const MaxBrowserSessionReplyBytes = 256 << 10

// BrowserReference identifies one active browser, not a desktop window or an
// approval. A fresh start invalidates the entire previous reference namespace.
type BrowserReference struct {
	SessionID  string `json:"session_id"`
	Owner      uint32 `json:"owner"`
	BrowserID  string `json:"browser_id"`
	Generation uint64 `json:"generation"`
}

type BrowserSessionStatus struct {
	Reference BrowserReference `json:"reference"`
	State     SessionState     `json:"state"`
	Busy      bool             `json:"busy"`
}

// BrowserReply requires an explicit stopped-action acknowledgment. Healthy
// describes the worker, not whether the requested assertion succeeded.
type BrowserReply struct {
	Value   jsontext.Value
	Stopped bool
	Healthy bool
}

// BrowserWorker is a trusted adapter boundary, not an approval bypass. Execute
// must enforce command, target, network, and evaluation policy. Close must return
// success only after all owned browser activity has stopped. Neither method may
// use operator displays, profiles, or credentials as a fallback.
type BrowserWorker interface {
	Execute(context.Context, jsontext.Value) (BrowserReply, *EngineError)
	Close(context.Context) *EngineError
}

// BrowserFactory opens an empty, headless, ephemeral browser only. The first
// context bounds startup. The second context owns the session lifetime. On
// failure the factory must return any worker that still needs cleanup.
// Persistent-profile selection requires a separate reviewed factory contract.
type BrowserFactory func(context.Context, context.Context, BrowserReference) (BrowserWorker, *EngineError)

type browserSessionSeal struct{ value byte }
type BrowserController struct{ seal *browserSessionSeal }

func (*BrowserController) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

type browserSessionRun struct{ cancel context.CancelFunc }

// BrowserSession owns one browser for one Spore session. It is not a browser
// implementation or a registered tool. The host must close it when the session
// ends. Do not copy a BrowserSession.
type BrowserSession struct {
	mu          sync.Mutex
	ctx         context.Context
	gate        *StageGate
	factory     BrowserFactory
	enabled     bool
	seal        *browserSessionSeal
	epoch       *Epoch
	status      BrowserSessionStatus
	worker      BrowserWorker
	run         *browserSessionRun
	life        context.Context
	releaseLife context.CancelFunc
	untracked   bool
}

func (*BrowserSession) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

func NewBrowserSession(ctx context.Context, gate *StageGate, owner uint32, session string, enabled bool, factory BrowserFactory) (*BrowserSession, *BrowserController, *EngineError) {
	if ctx == nil || gate == nil || !validID(session) {
		return nil, nil, Rejected(InvalidRequest)
	}
	if ctx.Err() != nil {
		return nil, nil, Rejected(Cancelled)
	}
	epoch, err := NewEpoch()
	if err != nil {
		return nil, nil, err
	}
	seal := &browserSessionSeal{value: 1}
	return &BrowserSession{ctx: ctx, gate: gate, factory: factory, enabled: enabled, seal: seal, epoch: epoch,
		status: BrowserSessionStatus{Reference: BrowserReference{SessionID: session, Owner: owner, Generation: epoch.Generation()}, State: Created}}, &BrowserController{seal}, nil
}

func (b *BrowserSession) trusted(c *BrowserController) bool {
	return b.seal != nil && c != nil && c.seal == b.seal
}

func browserUnknown() *EngineError {
	err := Rejected(OutcomeUnknown)
	err.Dispatched = DispatchUnknown
	return err
}

func browserBoundary(action func() *EngineError) (err *EngineError) {
	defer func() {
		if recover() != nil {
			err = browserUnknown()
		}
	}()
	return action()
}

func missingBrowserWorker(worker BrowserWorker) bool {
	if worker == nil {
		return true
	}
	value := reflect.ValueOf(worker)
	switch value.Kind() {
	case reflect.Chan, reflect.Func, reflect.Interface, reflect.Map, reflect.Pointer, reflect.Slice:
		return value.IsNil()
	}
	return false
}

func (b *BrowserSession) refreshLocked() {
	if b.life != nil && b.life.Err() != nil && b.worker != nil && b.status.State != Cancelling {
		b.status.State = Failed
	}
}

func (b *BrowserSession) Status() BrowserSessionStatus {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.refreshLocked()
	status := b.status
	status.Busy = b.run != nil
	return status
}

// beginLocked reserves the worker without holding the mutex across adapter code.
func (b *BrowserSession) beginLocked(ctx context.Context) (*browserSessionRun, context.Context, *EngineError) {
	if ctx == nil || b.ctx == nil {
		return nil, nil, Rejected(InvalidRequest)
	}
	if ctx.Err() != nil || b.ctx.Err() != nil {
		return nil, nil, Rejected(Cancelled)
	}
	if b.run != nil {
		return nil, nil, Rejected(InputBusy)
	}
	active, cancel := context.WithCancel(ctx)
	stop := context.AfterFunc(b.ctx, cancel)
	run := &browserSessionRun{cancel: func() { stop(); cancel() }}
	b.run = run
	return run, active, nil
}

func (b *BrowserSession) finish(run *browserSessionRun) {
	run.cancel()
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.run == run {
		b.run = nil
	}
}

// Start reuses a healthy active browser. Fresh explicitly closes its predecessor
// before startup. A busy fresh request cancels the active action and returns
// busy. It never assumes that cancellation has already stopped the action.
func (b *BrowserSession) Start(ctx context.Context, c *BrowserController, fresh bool) (BrowserReference, *EngineError) {
	b.mu.Lock()
	if !b.trusted(c) || !b.enabled {
		b.mu.Unlock()
		return BrowserReference{}, Rejected(PermissionDenied)
	}
	b.refreshLocked()
	if b.untracked {
		b.mu.Unlock()
		return BrowserReference{}, browserUnknown()
	}
	if b.run != nil {
		if fresh {
			b.run.cancel()
		}
		b.mu.Unlock()
		return BrowserReference{}, Rejected(InputBusy)
	}
	if ctx == nil {
		b.mu.Unlock()
		return BrowserReference{}, Rejected(InvalidRequest)
	}
	if ctx.Err() != nil || b.ctx.Err() != nil {
		b.mu.Unlock()
		return BrowserReference{}, Rejected(Cancelled)
	}
	if !fresh && b.status.State == Ready {
		reference := b.status.Reference
		b.mu.Unlock()
		return reference, nil
	}
	if !fresh && b.worker != nil {
		b.mu.Unlock()
		return BrowserReference{}, Rejected(OutcomeUnknown)
	}
	run, active, err := b.beginLocked(ctx)
	if err != nil {
		b.mu.Unlock()
		return BrowserReference{}, err
	}
	previous := b.worker
	b.mu.Unlock()
	defer b.finish(run)
	// Cleanup is allowed after stage revocation. It grants no new browser work.
	if previous != nil {
		if closeErr := browserBoundary(func() *EngineError { return previous.Close(active) }); closeErr != nil {
			b.mu.Lock()
			b.status.State = Failed
			b.mu.Unlock()
			return BrowserReference{}, closeErr
		}
		b.mu.Lock()
		b.worker = nil
		b.status.State = Closed
		b.status.Reference.BrowserID = ""
		b.releaseLife()
		b.releaseLife = nil
		b.life = nil
		b.mu.Unlock()
	}
	life, releaseLife, leaseErr := b.gate.acquire(b.ctx, HeadlessBrowserEffect)
	if leaseErr != nil {
		return BrowserReference{}, leaseErr
	}
	var opened BrowserWorker
	var reference BrowserReference
	dispatched := false
	_, err = b.gate.Run(active, HeadlessBrowserEffect, func(startup context.Context) (jsontext.Value, *EngineError) {
		dispatched = true
		if b.factory == nil {
			return nil, Rejected(Unsupported)
		}
		if epochErr := b.epoch.Restart(); epochErr != nil {
			return nil, epochErr
		}
		id, idErr := b.epoch.Issue(KindSession)
		if idErr != nil {
			return nil, idErr
		}
		b.mu.Lock()
		reference = b.status.Reference
		reference.BrowserID, reference.Generation = id, b.epoch.Generation()
		b.status.Reference, b.status.State = reference, Authorizing
		b.mu.Unlock()
		openErr := browserBoundary(func() *EngineError {
			var factoryErr *EngineError
			opened, factoryErr = b.factory(startup, life, reference)
			return factoryErr
		})
		if missingBrowserWorker(opened) {
			opened = nil
			if openErr == nil {
				openErr = browserUnknown()
			}
		}
		return nil, openErr
	})
	if err == nil && life.Err() != nil {
		err = browserUnknown()
	}
	b.mu.Lock()
	if dispatched {
		b.worker = opened
		b.untracked = opened == nil && err != nil && err.Code == OutcomeUnknown
		if err == nil {
			b.status.State = Ready
		} else {
			b.status.State = Failed
		}
	}
	if opened != nil || b.untracked {
		b.life, b.releaseLife = life, releaseLife
	} else {
		releaseLife()
	}
	b.mu.Unlock()
	if err != nil {
		return BrowserReference{}, err
	}
	return reference, nil
}

// Execute accepts only the current browser identity. Command authorization and
// page-reference validation remain the trusted adapter's responsibility.
func (b *BrowserSession) Execute(ctx context.Context, c *BrowserController, reference BrowserReference, command jsontext.Value) (jsontext.Value, *EngineError) {
	b.mu.Lock()
	if !b.trusted(c) || !b.enabled {
		b.mu.Unlock()
		return nil, Rejected(PermissionDenied)
	}
	b.refreshLocked()
	if b.status.State != Ready || reference != b.status.Reference || b.worker == nil {
		b.mu.Unlock()
		return nil, Rejected(TargetChanged)
	}
	if len(command) == 0 || len(command) > MaxBrowserSessionReplyBytes || !command.IsValid() {
		b.mu.Unlock()
		return nil, Rejected(InvalidRequest)
	}
	run, active, err := b.beginLocked(ctx)
	if err != nil {
		b.mu.Unlock()
		return nil, err
	}
	worker := b.worker
	b.mu.Unlock()
	defer b.finish(run)
	var reply BrowserReply
	dispatched := false
	value, err := b.gate.Run(active, HeadlessBrowserEffect, func(action context.Context) (jsontext.Value, *EngineError) {
		dispatched = true
		actionErr := browserBoundary(func() *EngineError {
			var workerErr *EngineError
			reply, workerErr = worker.Execute(action, command.Clone())
			return workerErr
		})
		if !reply.Stopped || !reply.Healthy {
			return nil, browserUnknown()
		}
		if actionErr != nil {
			return nil, actionErr
		}
		if len(reply.Value) == 0 || len(reply.Value) > MaxBrowserSessionReplyBytes || !reply.Value.IsValid() {
			reply.Healthy = false
			return nil, Rejected(Internal)
		}
		return reply.Value.Clone(), nil
	})
	if dispatched && (!reply.Stopped || !reply.Healthy) {
		b.mu.Lock()
		b.status.State = Failed
		b.mu.Unlock()
	}
	return value, err
}

// Close cancels an in-flight action and returns busy until the adapter confirms
// its return. Cleanup does not need a browser-execution stage grant.
func (b *BrowserSession) Close(ctx context.Context) *EngineError {
	if ctx == nil {
		return Rejected(InvalidRequest)
	}
	b.mu.Lock()
	if b.seal == nil {
		b.mu.Unlock()
		return Rejected(PermissionDenied)
	}
	if b.untracked {
		b.mu.Unlock()
		return browserUnknown()
	}
	if b.run != nil {
		b.run.cancel()
		b.mu.Unlock()
		return Rejected(InputBusy)
	}
	worker := b.worker
	if worker == nil {
		b.status.State = Closed
		b.status.Reference.BrowserID = ""
		b.mu.Unlock()
		return nil
	}
	// Cleanup must remain possible after the owning session context is cancelled.
	active, cancel := context.WithCancel(ctx)
	run := &browserSessionRun{cancel: cancel}
	b.run = run
	b.status.State = Cancelling
	b.mu.Unlock()
	defer b.finish(run)
	if err := browserBoundary(func() *EngineError { return worker.Close(active) }); err != nil {
		b.mu.Lock()
		b.status.State = Failed
		b.mu.Unlock()
		return err
	}
	b.mu.Lock()
	b.worker = nil
	b.status.State = Closed
	b.status.Reference.BrowserID = ""
	b.releaseLife()
	b.releaseLife = nil
	b.life = nil
	b.mu.Unlock()
	return nil
}
