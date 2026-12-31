package computeruse

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"sync"
)

// ExecutionStage is host policy, not a model-facing request parameter.
// No stage permits operator-desktop access. Private GUI execution is not enabled.
type ExecutionStage uint8

const (
	CodeOnly ExecutionStage = iota
	BrowserFixtures
)

// Effect describes a trusted adapter's operation, not a classification of shell
// text. A callback must not hide a different effect behind this classification.
type Effect uint8

const (
	MetadataEffect Effect = iota + 1
	HeadlessBrowserEffect
	HeadedBrowserEffect
	DesktopObservationEffect
	DesktopInputEffect
	GUIFileOpenEffect
)

// StageController belongs to trusted host code. Its zero value has no authority.
type StageController struct{ seal [32]byte }

// StageGate restricts dispatch and cancels active callbacks on policy changes.
// It is not a sandbox, a process launcher, or a shell-command classifier.
// Do not copy a StageGate. Callbacks must honor cancellation before each effect.
type StageGate struct {
	mu     sync.Mutex
	seal   [32]byte
	stage  ExecutionStage
	closed bool
	active map[*stageRun]context.CancelFunc
}

// A nonzero size keeps concurrent run pointers distinct.
type stageRun struct{ _ byte }

func NewStageGate() (*StageGate, *StageController, *EngineError) {
	var seal [32]byte
	if _, err := rand.Read(seal[:]); err != nil {
		return nil, nil, Rejected(Internal)
	}
	return &StageGate{seal: seal, active: make(map[*stageRun]context.CancelFunc)}, &StageController{seal: seal}, nil
}

// UnmarshalJSON prevents saved state or tool arguments from setting host policy.
func (*StageGate) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

func (g *StageGate) controller(c *StageController) bool {
	return g.active != nil && c != nil && subtle.ConstantTimeCompare(g.seal[:], c.seal[:]) == 1
}

// SetStage requires trusted authorization outside the model channel. Updating
// policy cancels active work, even when the selected stage stays unchanged.
func (g *StageGate) SetStage(c *StageController, stage ExecutionStage) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) || g.closed {
		return Rejected(PermissionDenied)
	}
	if stage != CodeOnly && stage != BrowserFixtures {
		return Rejected(InvalidRequest)
	}
	g.stage = stage
	for _, cancel := range g.active {
		cancel()
	}
	return nil
}

// Close revokes future dispatch and cancels callbacks without waiting for them.
// Cleanup of a callback's owned resources remains the adapter's responsibility.
func (g *StageGate) Close(c *StageController) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) {
		return Rejected(PermissionDenied)
	}
	g.closed = true
	for _, cancel := range g.active {
		cancel()
	}
	return nil
}

// acquire keeps owned worker lifetimes revocable between individual calls.
func (g *StageGate) acquire(ctx context.Context, effect Effect) (context.Context, context.CancelFunc, *EngineError) {
	if ctx == nil || effect < MetadataEffect || effect > GUIFileOpenEffect {
		return nil, nil, Rejected(InvalidRequest)
	}
	if g == nil {
		return nil, nil, Rejected(PermissionDenied)
	}
	g.mu.Lock()
	if g.active == nil || g.closed || (effect != MetadataEffect && (g.stage != BrowserFixtures || effect != HeadlessBrowserEffect)) {
		g.mu.Unlock()
		return nil, nil, Rejected(PermissionDenied)
	}
	if ctx.Err() != nil {
		g.mu.Unlock()
		return nil, nil, Rejected(Cancelled)
	}
	run := new(stageRun)
	active, cancel := context.WithCancel(ctx)
	g.active[run] = cancel
	g.mu.Unlock()
	return active, func() {
		cancel()
		g.mu.Lock()
		delete(g.active, run)
		g.mu.Unlock()
	}, nil
}

// Run checks current policy at callback dispatch, not at request preparation.
// Later revocation cancels the callback. It cannot roll back external effects.
func (g *StageGate) Run(ctx context.Context, effect Effect, action func(context.Context) (jsontext.Value, *EngineError)) (jsontext.Value, *EngineError) {
	if action == nil {
		return nil, Rejected(InvalidRequest)
	}
	active, release, denied := g.acquire(ctx, effect)
	if denied != nil {
		return nil, denied
	}
	defer release()
	if active.Err() != nil {
		return nil, Rejected(Cancelled)
	}
	value, err := action(active)
	if err == nil && active.Err() != nil {
		return nil, &EngineError{Code: Cancelled, Dispatched: DispatchUnknown, Message: "The operation was cancelled.", Recovery: "Check the operation state before another attempt."}
	}
	return value, err
}

type stageBackend struct {
	gate    *StageGate
	ctx     context.Context
	backend Backend
}

// Wrap applies stage restrictions to existing Invoke, InvokeJSON, and InvokeRPC
// callers. Logical session metadata remains available; desktop open and all
// observations and input remain denied in both currently supported stages.
func (g *StageGate) Wrap(ctx context.Context, backend Backend) (Backend, *EngineError) {
	if ctx == nil || backend == nil {
		return nil, Rejected(InvalidRequest)
	}
	return &stageBackend{gate: g, ctx: ctx, backend: backend}, nil
}

func (b *stageBackend) Call(call *ValidatedCall) (jsontext.Value, *EngineError) {
	if call == nil || call.deadline.IsZero() {
		return nil, Rejected(InvalidRequest)
	}
	effect := DesktopObservationEffect
	switch call.request.tool {
	case ToolExecute:
		effect = DesktopInputEffect
	case ToolSession:
		var head struct {
			Operation string `json:"operation"`
		}
		if json.Unmarshal(call.request.arguments, &head) != nil {
			return nil, Rejected(InvalidRequest)
		}
		switch head.Operation {
		case "status", "capabilities", "cancel", "close":
			effect = MetadataEffect
		}
	}
	ctx, cancel := context.WithDeadline(b.ctx, call.deadline)
	defer cancel()
	return b.gate.Run(ctx, effect, func(context.Context) (jsontext.Value, *EngineError) {
		return b.backend.Call(call)
	})
}
