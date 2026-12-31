package computeruse

import (
	"encoding/json/v2"
	"time"
)

// UnmarshalJSON prevents restored or model-facing state from granting access.
func (*Guard) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

func observationCall(call *ValidatedCall) (*ObserveState, *EngineError) {
	if call == nil || call.request.tool != ToolObserve || call.deadline.IsZero() {
		return nil, Rejected(InvalidRequest)
	}
	var request ObserveState
	if json.Unmarshal(call.request.arguments, &request) != nil || request.Operation != "state" {
		return nil, Rejected(InvalidRequest)
	}
	return &request, nil
}

func (g *Guard) observationScope(request *ObserveState, evidence TargetEvidence) *EngineError {
	if !g.enabled || evidence.Owner != g.owner || evidence.SessionID != g.sessionID || request.SessionID != g.sessionID || evidence.Generation != g.generation {
		return Rejected(PermissionDenied)
	}
	if !evidence.Verified || evidence.WindowID != request.Target.WindowID {
		return Rejected(TargetChanged)
	}
	if !g.apps[evidence.AppID] || evidence.Class != Normal {
		return Rejected(PermissionDenied)
	}
	if !evidence.CapabilitySupported {
		return Rejected(Unsupported)
	}
	return nil
}

// ApproveObservation requires trusted consent for one exact state observation.
// Read-only access alone does not grant capture or accessibility observation.
// CapturePolicy must separately authorize any remote image delivery.
func (g *Guard) ApproveObservation(c *Controller, call *ValidatedCall, evidence TargetEvidence, now, expires time.Time) *EngineError {
	g.mu.Lock()
	defer g.mu.Unlock()
	if !g.controller(c) {
		return Rejected(PermissionDenied)
	}
	request, err := observationCall(call)
	if err != nil {
		return err
	}
	if err = g.observationScope(request, evidence); err != nil {
		return err
	}
	if !now.Before(expires) || expires.After(now.Add(30*time.Second)) || expires.After(call.deadline) {
		return Rejected(PermissionDenied)
	}
	digest, err := policyDigest(request, evidence)
	if err != nil {
		return err
	}
	g.observationApproval = &approval{digest: digest, expires: expires}
	return nil
}

// Observe consumes exact observation consent before the callback, including
// failure or panic. It never grants input, focus, clipboard, or export rights.
// The callback must not call another method of this Guard.
func (g *Guard) Observe(call *ValidatedCall, evidence TargetEvidence, now time.Time, operation func() (any, *EngineError)) (any, *EngineError) {
	if operation == nil {
		return nil, Rejected(InvalidRequest)
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	request, err := observationCall(call)
	if err != nil {
		return nil, err
	}
	if err = g.observationScope(request, evidence); err != nil {
		return nil, err
	}
	if !now.Before(call.deadline) {
		g.observationApproval = nil
		return nil, Rejected(Timeout)
	}
	approved := g.observationApproval
	g.observationApproval = nil
	if approved == nil {
		return nil, Rejected(ApprovalRequired)
	}
	digest, err := policyDigest(request, evidence)
	if err != nil {
		return nil, err
	}
	if !now.Before(approved.expires) || digest != approved.digest {
		return nil, Rejected(ApprovalRequired)
	}
	return operation()
}
