package computeruse

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"math"
	"sync"
	"time"
)

// CapturePolicy keeps local capture and remote export as separate permissions.
type CapturePolicy struct {
	LocalCapture      bool
	RemoteImageExport bool
}

func (p CapturePolicy) Check(call *ValidatedCall, remoteCapable bool) *EngineError {
	if call == nil || call.deadline.IsZero() {
		return Rejected(InvalidRequest)
	}
	screenshot := false
	switch call.request.tool {
	case ToolObserve:
		var v ObserveState
		if json.Unmarshal(call.request.arguments, &v) == nil && v.Operation == "state" {
			screenshot = v.Include.Screenshot
		}
	case ToolExecute:
		var v ExecuteRequest
		if json.Unmarshal(call.request.arguments, &v) != nil {
			return Rejected(InvalidRequest)
		}
		screenshot = v.ObserveAfter.Screenshot
	}
	if screenshot && (!p.LocalCapture || remoteCapable && !p.RemoteImageExport) {
		return Rejected(PermissionDenied)
	}
	return nil
}

type AuditRecord struct {
	RequestHash   string     `json:"request_hash"`
	TargetHash    string     `json:"target_hash"`
	Allowed       bool       `json:"allowed"`
	Dispatched    Dispatched `json:"dispatched"`
	Status        *ErrorCode `json:"status"`
	ElapsedMicros uint64     `json:"elapsed_micros"`
}
type Counters struct {
	ActionsDispatchedTotal  uint64 `json:"actions_dispatched_total"`
	ActionsUnconfirmedTotal uint64 `json:"actions_unconfirmed_total"`
	StaleRefsTotal          uint64 `json:"stale_refs_total"`
	PolicyDeniedTotal       uint64 `json:"policy_denied_total"`
	CancelledTotal          uint64 `json:"cancelled_total"`
}

// Audit is a bounded in-memory sink. It never calls an external logger or saves
// payloads. A full sink refuses new mutations. Do not copy an Audit.
type Audit struct {
	mu       sync.Mutex
	records  []AuditRecord
	capacity int
	counters Counters
}

func NewAudit(capacity int) (*Audit, *EngineError) {
	if capacity < 1 || capacity > 256 {
		return nil, Rejected(Internal)
	}
	return &Audit{capacity: capacity}, nil
}
func (a *Audit) Drain() []AuditRecord {
	a.mu.Lock()
	defer a.mu.Unlock()
	records := a.records
	a.records = nil
	return records
}
func (a *Audit) Counters() Counters { a.mu.Lock(); defer a.mu.Unlock(); return a.counters }
func auditHash(s string) string     { hash := sha256.Sum256([]byte(s)); return hex.EncodeToString(hash[:]) }
func increment(v *uint64) {
	if *v < math.MaxUint64 {
		*v++
	}
}

// Execute reserves evidence before any effect. A callback panic propagates but
// leaves a record with an unknown outcome. The callback must not call this Audit.
func (a *Audit) Execute(requestID, targetID string, allowed bool, operation func() (any, *EngineError)) (any, *EngineError) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.capacity == 0 || len(a.records) >= a.capacity || len(requestID) > 128 || len(targetID) > 128 {
		return nil, Rejected(Internal)
	}
	started := time.Now()
	status := OutcomeUnknown
	dispatch := NotDispatched
	if allowed {
		dispatch = DispatchUnknown
	}
	index := len(a.records)
	a.records = append(a.records, AuditRecord{RequestHash: auditHash(requestID), TargetHash: auditHash(targetID), Allowed: allowed, Dispatched: dispatch, Status: &status})
	var value any
	var err *EngineError
	if allowed {
		value, err = operation()
	} else {
		err = Rejected(PermissionDenied)
	}
	dispatch = DispatchUnknown
	var resultStatus *ErrorCode
	if err != nil {
		dispatch = err.Dispatched
		code := err.Code
		resultStatus = &code
	}
	if dispatch != NotDispatched {
		increment(&a.counters.ActionsUnconfirmedTotal)
	}
	if dispatch == WasDispatched {
		increment(&a.counters.ActionsDispatchedTotal)
	}
	if !allowed {
		increment(&a.counters.PolicyDeniedTotal)
	}
	if resultStatus != nil {
		switch *resultStatus {
		case Cancelled:
			increment(&a.counters.CancelledTotal)
		case StaleFrame, StaleSnapshot:
			increment(&a.counters.StaleRefsTotal)
		}
	}
	r := &a.records[index]
	r.Dispatched = dispatch
	r.Status = resultStatus
	r.ElapsedMicros = uint64(max(0, time.Since(started).Microseconds()))
	return value, err
}
