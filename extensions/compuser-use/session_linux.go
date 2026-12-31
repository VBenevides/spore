//go:build linux

package computeruse

import (
	"context"
	"net"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

// ServeConnection serves metadata over one owned, authenticated Unix connection.
// It starts no process or listener. The caller owns its PrivateListener lifetime.
// A disconnected or failed exchange is never replayed.
func (w *SessionWorker) ServeConnection(connection *net.UnixConn) *EngineError {
	if connection == nil {
		return Rejected(InvalidRequest)
	}
	defer cleanup.Close(connection)
	uid, err := peerUID(connection)
	if err != nil || ValidatePeerUID(uid, w.owner) != nil {
		return Rejected(PermissionDenied)
	}
	// Interrupt reads independently. A close RPC can still write its final reply.
	// Writes remain bounded by their own deadline, not an unbounded audit path.
	stop := context.AfterFunc(w.ctx, func() { _ = connection.SetReadDeadline(time.Now()) })
	defer stop()
	for {
		if w.ctx.Err() != nil {
			return Rejected(Cancelled)
		}
		deadline := time.Now().Add(time.Duration(MaxDeadlineMS) * time.Millisecond)
		if parent, ok := w.ctx.Deadline(); ok && parent.Before(deadline) {
			deadline = parent
		}
		if connection.SetDeadline(deadline) != nil {
			return Rejected(Internal)
		}
		if w.ctx.Err() != nil {
			return Rejected(Cancelled)
		}
		request, requestErr := ReadRequest(connection)
		if requestErr != nil {
			if w.ctx.Err() != nil {
				return Rejected(Cancelled)
			}
			if !time.Now().Before(deadline) {
				return Rejected(Timeout)
			}
			return requestErr
		}
		now := time.Now()
		reply, callErr := InvokeRPC(w, request, now, now)
		if callErr != nil {
			return callErr
		}
		if writeErr := WriteReply(connection, reply); writeErr != nil {
			w.mu.Lock()
			_ = w.finishLocked(Failed)
			w.mu.Unlock()
			return writeErr
		}
		if w.ctx.Err() != nil {
			return Rejected(Cancelled)
		}
	}
}
