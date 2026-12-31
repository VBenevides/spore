package computeruse

import (
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/binary"
	"encoding/json/v2"
	"sync"
	"time"
)

type TargetClass uint8

const (
	Normal TargetClass = iota
	Sensitive
	LockScreen
	Elevation
)

// TargetEvidence comes only from a trusted resolver's current inspection.
// It is never decoded from model-facing arguments.
type TargetEvidence struct {
	Owner               uint32
	SessionID           string
	Generation          uint64
	WindowID            string
	AppID               string
	StateDigest         [32]byte
	Verified            bool
	Class               TargetClass
	CapabilitySupported bool
}

// Controller is a separate, non-serializable authority held by the trusted UI.
// Its zero value grants no authority. Never expose it through a tool adapter.
type Controller struct{ seal [32]byte }
type approval struct {
	digest  [32]byte
	expires time.Time
}

// Guard protects one session. Access initially remains read-only even when
// the session request asked for read-write access. Do not copy a Guard.
type Guard struct {
	mu                  sync.Mutex
	seal                [32]byte
	enabled             bool
	owner               uint32
	sessionID           string
	generation          uint64
	access              Access
	apps                map[string]bool
	allowTakeover       bool
	approval            *approval
	observationApproval *approval
}

func NewGuard(enabled bool, owner uint32, sessionID string, generation uint64, apps []string) (*Guard, *Controller, *EngineError) {
	if len(sessionID) == 0 || len(sessionID) > 128 || generation == 0 {
		return nil, nil, Rejected(InvalidRequest)
	}
	var seal [32]byte
	if _, e := rand.Read(seal[:]); e != nil {
		return nil, nil, Rejected(Internal)
	}
	allowed := map[string]bool{}
	for _, a := range apps {
		allowed[a] = true
	}
	return &Guard{seal: seal, enabled: enabled, owner: owner, sessionID: sessionID, generation: generation, access: ReadOnly, apps: allowed}, &Controller{seal: seal}, nil
}
func (g *Guard) Discover() []Tool {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.enabled {
		return []Tool{}
	}
	return []Tool{ToolSession, ToolObserve, ToolExecute}
}
func (g *Guard) Access() Access { g.mu.Lock(); defer g.mu.Unlock(); return g.access }
func (g *Guard) controller(c *Controller) bool {
	return c != nil && g.generation != 0 && subtle.ConstantTimeCompare(g.seal[:], c.seal[:]) == 1
}

// SetAccess is called only after local user confirmation. It does not show UI.
func (g *Guard) SetAccess(c *Controller, access Access, takeover bool) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) {
		return Rejected(PermissionDenied)
	}
	if access != ReadOnly && access != ReadWrite {
		return Rejected(InvalidRequest)
	}
	g.access = access
	g.allowTakeover = takeover
	g.approval = nil
	g.observationApproval = nil
	return nil
}
func (g *Guard) Restart(c *Controller, generation uint64) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) {
		return Rejected(PermissionDenied)
	}
	if generation <= g.generation {
		return Rejected(InvalidRequest)
	}
	g.generation = generation
	g.access = ReadOnly
	g.allowTakeover = false
	g.approval = nil
	g.observationApproval = nil
	return nil
}
func (g *Guard) scope(r *ExecuteRequest, e TargetEvidence) *EngineError {
	if !g.enabled || g.access != ReadWrite || e.Owner != g.owner || e.SessionID != g.sessionID || r.SessionID != g.sessionID || e.Generation != g.generation {
		return Rejected(PermissionDenied)
	}
	if !e.Verified || e.WindowID != r.Target.WindowID {
		return Rejected(TargetChanged)
	}
	if !g.apps[e.AppID] || e.Class != Normal {
		return Rejected(PermissionDenied)
	}
	if r.Delivery == Background {
		return Rejected(BackgroundUnavailable)
	}
	if !g.allowTakeover {
		return Rejected(PermissionDenied)
	}
	if !e.CapabilitySupported {
		return Rejected(Unsupported)
	}
	return nil
}
func executeCall(call *ValidatedCall) (*ExecuteRequest, *EngineError) {
	if call == nil || call.request.tool != ToolExecute || call.deadline.IsZero() {
		return nil, Rejected(InvalidRequest)
	}
	var r ExecuteRequest
	// All bytes have already passed strict validation and remain immutable.
	if json.Unmarshal(call.request.arguments, &r) != nil {
		return nil, Rejected(InvalidRequest)
	}
	return &r, nil
}
func policyDigest(r any, e TargetEvidence) ([32]byte, *EngineError) {
	// JSON is re-encoded from the typed request, not hashed from untrusted key order.
	b, err := json.Marshal(r)
	if err != nil {
		return [32]byte{}, Rejected(InvalidRequest)
	}
	hash := sha256.New()
	_, _ = hash.Write(b)
	var number [8]byte
	binary.BigEndian.PutUint32(number[:4], e.Owner)
	_, _ = hash.Write(number[:4])
	binary.BigEndian.PutUint64(number[:], e.Generation)
	_, _ = hash.Write(number[:])
	binary.BigEndian.PutUint64(number[:], uint64(len(e.AppID)))
	_, _ = hash.Write(number[:])
	_, _ = hash.Write([]byte(e.AppID))
	_, _ = hash.Write(e.StateDigest[:])
	var digest [32]byte
	copy(digest[:], hash.Sum(nil))
	return digest, nil
}

// Approve binds exact validated input and target state. No token is returned.
func (g *Guard) Approve(c *Controller, call *ValidatedCall, evidence TargetEvidence, now, expires time.Time) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) {
		return Rejected(PermissionDenied)
	}
	r, err := executeCall(call)
	if err != nil {
		return err
	}
	if err = g.scope(r, evidence); err != nil {
		return err
	}
	if !now.Before(expires) || expires.After(now.Add(30*time.Second)) || expires.After(call.deadline) {
		return Rejected(PermissionDenied)
	}
	digest, err := policyDigest(r, evidence)
	if err != nil {
		return err
	}
	g.approval = &approval{digest, expires}
	return nil
}

// Execute consumes approval before dispatch, including failure or panic.
// The backend still owns leases, focus, reference and deadline revalidation.
// The mutex is held until the callback ends, matching Rust's exclusive borrow;
// the callback must not call other methods of this Guard.
func (g *Guard) Execute(call *ValidatedCall, evidence TargetEvidence, now time.Time, operation func() (any, *EngineError)) (any, *EngineError) {
	g.mu.Lock()
	defer g.mu.Unlock()
	r, err := executeCall(call)
	if err != nil {
		return nil, err
	}
	if err = g.scope(r, evidence); err != nil {
		return nil, err
	}
	if !now.Before(call.deadline) {
		g.approval = nil
		return nil, Rejected(Timeout)
	}
	approved := g.approval
	g.approval = nil
	if approved == nil {
		return nil, Rejected(ApprovalRequired)
	}
	digest, err := policyDigest(r, evidence)
	if err != nil {
		return nil, err
	}
	if !now.Before(approved.expires) || approved.digest != digest {
		return nil, Rejected(ApprovalRequired)
	}
	value, err := operation()
	if err != nil && err.RequestID == nil {
		copy := *err
		id := r.RequestID
		copy.RequestID = &id
		err = &copy
	}
	return value, err
}
