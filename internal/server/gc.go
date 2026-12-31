package server

import (
	"os"
	"runtime/debug"
	"sync/atomic"
)

// A higher collection target costs less CPU and more memory. A run is short, so
// it is used until the first turn ends. A long session then keeps the default,
// and its peak memory does not grow.
const (
	startGCPercent   = 200
	sessionGCPercent = 100
)

var gcRaised atomic.Bool

// SetGCTarget raises the collection target of this process, unless the user
// chose one. A resumed history costs memory at a higher target and saves no
// time, so it keeps the default. It changes no environment variable, so child
// processes keep their own target, and a GOMEMLIMIT of the user still applies.
func SetGCTarget(resumed bool) {
	if !resumed && os.Getenv("GOGC") == "" {
		debug.SetGCPercent(startGCPercent)
		gcRaised.Store(true)
	}
}

// endStartGCTarget goes back to the default once.
func endStartGCTarget() {
	if gcRaised.CompareAndSwap(true, false) {
		debug.SetGCPercent(sessionGCPercent)
	}
}
