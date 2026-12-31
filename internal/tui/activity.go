package tui

import (
	"math"
	"time"
)

// Activity combines local monotonic time and server samples. Stale samples
// never make the displayed clock run backwards, and a finished clock is frozen.
type Activity struct {
	start            time.Time
	offset, finished time.Duration
	started, stopped bool
}

func (a *Activity) Start(now time.Time) { *a = Activity{start: now, started: true} }
func (a *Activity) Started() bool       { return a.started }
func (a *Activity) Sample(elapsed time.Duration, now time.Time) {
	if !a.started || a.stopped {
		return
	}
	a.offset = max(a.Elapsed(now), elapsed)
	a.start = now
}
func (a *Activity) Finish(now time.Time) {
	if a.started {
		a.finished = a.Elapsed(now)
		a.stopped = true
	}
}
func (a *Activity) Elapsed(now time.Time) time.Duration {
	if a.stopped {
		return a.finished
	}
	if !a.started {
		return 0
	}
	delta := max(now.Sub(a.start), 0)
	if delta > time.Duration(math.MaxInt64)-a.offset {
		return time.Duration(math.MaxInt64)
	}
	return a.offset + delta
}
