package sandbox

import (
	"fmt"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// Opt-in timing counters of this process, on with SPORE_UI_TIMING=1. The
// report holds numbers only.

var timingEnabled = sync.OnceValue(func() bool { return os.Getenv("SPORE_UI_TIMING") == "1" })

var loopLongest, scans, scanTotal, scanLongest, cacheHits atomic.Int64

func storeMax(value *atomic.Int64, candidate int64) {
	for {
		old := value.Load()
		if candidate <= old || value.CompareAndSwap(old, candidate) {
			return
		}
	}
}

// LoopTimer measures how long an event loop needs to wait for events again
// after one woke it.
type LoopTimer struct{ woke atomic.Pointer[time.Time] }

// Wake marks the moment an event arrived.
func (l *LoopTimer) Wake() {
	if timingEnabled() {
		now := time.Now()
		l.woke.Store(&now)
	}
}

// Finish runs before the loop waits again.
func (l *LoopTimer) Finish() {
	if woke := l.woke.Swap(nil); woke != nil {
		storeMax(&loopLongest, int64(time.Since(*woke)))
	}
}

// ScanTimer records one secret scan when the returned function runs.
func ScanTimer() func() {
	if !timingEnabled() {
		return func() {}
	}
	started := time.Now()
	return func() {
		elapsed := int64(time.Since(started))
		scans.Add(1)
		scanTotal.Add(elapsed)
		storeMax(&scanLongest, elapsed)
	}
}

// CacheHit counts one read of cached file content.
func CacheHit() {
	if timingEnabled() {
		cacheHits.Add(1)
	}
}

// TimingReport is the report line. It is absent when timing is off.
func TimingReport() (string, bool) {
	if !timingEnabled() {
		return "", false
	}
	millis := func(value *atomic.Int64) float64 { return float64(value.Load()) / float64(time.Millisecond) }
	// The client finds the line on stderr by its prefix.
	return fmt.Sprintf("server timing: loop_longest_ms=%.1f secret_scans=%d secret_scan_total_ms=%.1f secret_scan_longest_ms=%.1f content_cache_hits=%d",
		millis(&loopLongest), scans.Load(), millis(&scanTotal), millis(&scanLongest), cacheHits.Load()), true
}
