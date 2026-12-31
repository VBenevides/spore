package computeruse

import "sync"

// MaxActionClaims bounds the requests that one session can dispatch.
const MaxActionClaims = 4096

// CheckFramePoint accepts a point only inside the named frame. Width and height
// are in pixels, so the far edge is outside.
func CheckFramePoint(p Point, frameID string, width, height int) *EngineError {
	if !validPoint(p) {
		return Rejected(InvalidRequest)
	}
	if p.FrameID != frameID {
		return Rejected(StaleFrame)
	}
	if p.XPX >= float64(width) || p.YPX >= float64(height) {
		return Rejected(InvalidRequest)
	}
	return nil
}

// ActionGuard permits one dispatch for each request against the current frame.
// It confers no authority. A full guard refuses new requests and never forgets
// an old one, so a replay cannot become valid. Do not copy an ActionGuard.
type ActionGuard struct {
	mu      sync.Mutex
	claimed map[string]struct{}
}

func (g *ActionGuard) Claim(requestID, observedFrame, currentFrame string) *EngineError {
	if !validID(requestID) {
		return Rejected(InvalidRequest)
	}
	if !validID(observedFrame) || observedFrame != currentFrame {
		return Rejected(StaleFrame)
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	if _, found := g.claimed[requestID]; found {
		return Rejected(InvalidRequest)
	}
	if len(g.claimed) >= MaxActionClaims {
		return Rejected(Internal)
	}
	if g.claimed == nil {
		g.claimed = map[string]struct{}{}
	}
	g.claimed[requestID] = struct{}{}
	return nil
}
