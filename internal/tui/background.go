package tui

import (
	"fmt"
	"slices"
	"time"
)

// Latest runs one lazy background job with at most one queued input and one
// revision-keyed result. Rendering only enqueues or polls and never waits.
type Latest[I comparable, O any] struct {
	job     func(I) O
	input   chan I
	result  chan latestResult[I, O]
	worker  bool
	wanted  *I
	cached  *latestCached[I, O]
	pending bool
	ttl     time.Duration
	expired *time.Duration
}
type latestResult[I any, O any] struct {
	input I
	value O
}
type latestCached[I any, O any] struct {
	key   I
	value O
	stamp time.Time
}

func NewLatest[I comparable, O any](job func(I) O) *Latest[I, O] {
	return &Latest[I, O]{job: job}
}

func (l *Latest[I, O]) startWorker() {
	if l.worker || l.job == nil {
		return
	}
	l.input = make(chan I, 1)
	l.result = make(chan latestResult[I, O], 1)
	job, input, result := l.job, l.input, l.result
	l.job = nil
	l.worker = true
	go func() {
		// A panic would end the process before the terminal is restored, so
		// a failed job gives the zero result.
		run := func(key I) (value O) {
			defer func() { _ = recover() }()
			return job(key)
		}
		for key := range input {
			result <- latestResult[I, O]{input: key, value: run(key)}
		}
	}()
}

func (l *Latest[I, O]) lifetime() time.Duration {
	if l.expired != nil && *l.expired < l.ttl {
		return *l.expired
	}
	return l.ttl
}

// Update records the wanted input and starts a job when no result is fresh.
func (l *Latest[I, O]) Update(input I, ttl time.Duration, now time.Time) bool {
	key := input
	l.wanted = &key
	l.ttl = ttl
	changed := l.Poll(now)
	fresh := l.cached != nil && l.cached.key == input && now.Sub(l.cached.stamp) < l.lifetime()
	if !l.pending && !fresh {
		l.startWorker()
		if l.input != nil {
			select {
			case l.input <- input:
				l.pending = true
				l.expired = nil
			default:
			}
		}
	}
	return changed
}

// Expire limits the cached value age until the next job starts.
func (l *Latest[I, O]) Expire(minAge time.Duration) {
	age := minAge
	l.expired = &age
}

func (l *Latest[I, O]) Poll(now time.Time) bool {
	if l.result == nil {
		return false
	}
	select {
	case received := <-l.result:
		l.pending = false
		if l.wanted != nil && *l.wanted == received.input {
			l.cached = &latestCached[I, O]{key: received.input, value: received.value, stamp: now}
			return true
		}
	default:
	}
	return false
}

func (l *Latest[I, O]) Refresh(now time.Time) bool {
	if l.wanted != nil {
		return l.Update(*l.wanted, l.ttl, now)
	}
	return l.Poll(now)
}

func (l *Latest[I, O]) Value(input I) (O, bool) {
	if l.cached != nil && l.cached.key == input {
		return l.cached.value, true
	}
	var zero O
	return zero, false
}

func (l *Latest[I, O]) Clear() {
	l.wanted = nil
	l.cached = nil
}

func (l *Latest[I, O]) Deadline(now time.Time) *time.Time {
	if l.pending {
		deadline := now.Add(10 * time.Millisecond)
		return &deadline
	}
	if l.cached != nil {
		deadline := l.cached.stamp.Add(l.lifetime())
		return &deadline
	}
	return nil
}

// Recorder collects opt-in input-to-frame latencies. It stores only durations
// and fixed stage names, never content.
const MaxTimingSamples = 4096

type TimingStage struct {
	P50, P95, Max time.Duration
	Samples       int
}
type TimingReport struct {
	Input, Draw, Persist TimingStage
}
type FrameTiming struct {
	enabled              bool
	input, draw, persist []time.Duration
}

func NewFrameTiming(enabled bool) *FrameTiming { return &FrameTiming{enabled: enabled} }
func (r *FrameTiming) Enabled() bool           { return r.enabled }
func (r *FrameTiming) Input(elapsed time.Duration) {
	if r.enabled && len(r.input) < MaxTimingSamples {
		r.input = append(r.input, elapsed)
	}
}
func (r *FrameTiming) Draw(elapsed time.Duration) {
	if r.enabled && len(r.draw) < MaxTimingSamples {
		r.draw = append(r.draw, elapsed)
	}
}
func (r *FrameTiming) Persist(elapsed time.Duration) {
	if r.enabled && len(r.persist) < MaxTimingSamples {
		r.persist = append(r.persist, elapsed)
	}
}
func (r *FrameTiming) Summary() *TimingReport {
	if !r.enabled || len(r.input) == 0 {
		return nil
	}
	return &TimingReport{Input: timingStage(r.input), Draw: timingStage(r.draw), Persist: timingStage(r.persist)}
}
func timingStage(samples []time.Duration) TimingStage {
	if len(samples) == 0 {
		return TimingStage{}
	}
	sorted := append([]time.Duration(nil), samples...)
	slices.Sort(sorted)
	pick := func(percent int) time.Duration {
		index := (len(sorted)*percent+99)/100 - 1
		if index < 0 {
			index = 0
		}
		return sorted[index]
	}
	return TimingStage{P50: pick(50), P95: pick(95), Max: sorted[len(sorted)-1], Samples: len(sorted)}
}

func (r *TimingReport) Lines() [3]string {
	line := func(name string, stage TimingStage) string {
		return fmt.Sprintf("ui-timing stage=%s samples=%d p50_ms=%.3f p95_ms=%.3f max_ms=%.3f",
			name, stage.Samples, stage.P50.Seconds()*1000, stage.P95.Seconds()*1000, stage.Max.Seconds()*1000)
	}
	return [3]string{line("input", r.Input), line("draw", r.Draw), line("persist", r.Persist)}
}

// Redraw coalesces input, ordinary changes, and active-clock animation.
type Redraw struct {
	last              *time.Time
	dirty, inputDirty bool
}

func (r *Redraw) Changed()      { r.dirty = true }
func (r *Redraw) InputChanged() { r.inputDirty = true }
func (r *Redraw) Drawn(now time.Time) {
	r.last = &now
	r.dirty = false
	r.inputDirty = false
}
func (r *Redraw) Deadline(now time.Time, active bool) *time.Time {
	if r.last == nil {
		return &now
	}
	if r.inputDirty {
		value := r.last.Add(16 * time.Millisecond)
		if now.After(value) {
			value = now
		}
		return &value
	}
	if r.dirty {
		value := r.last.Add(33 * time.Millisecond)
		if now.After(value) {
			value = now
		}
		return &value
	}
	if active {
		value := r.last.Add(250 * time.Millisecond)
		if now.After(value) {
			value = now
		}
		return &value
	}
	return nil
}
func (r *Redraw) Ready(now time.Time, active bool) bool {
	d := r.Deadline(now, active)
	return d != nil && !d.After(now)
}

// Resized reports whether a new terminal size needs a full repaint. A nil
// pointer is the first undrawn frame and becomes the recorded size.
func Resized(drawn **[2]int, size [2]int) bool {
	changed := *drawn == nil || **drawn != size
	copy := size
	*drawn = &copy
	return changed
}

// Spinner frames follow one shared clock.
const SpinnerPhase = 250 * time.Millisecond

var spinnerGlyphs = [4]string{"◐", "◓", "◑", "◒"}
var spinnerASCII = [4]string{"|", "/", "-", "\\"}

const SpinnerStopped = "○"

var spinnerOrigin = time.Now()

func SpinnerGlyph(now time.Time, ascii bool) string {
	frames := spinnerGlyphs
	if ascii {
		frames = spinnerASCII
	}
	elapsed := now.Sub(spinnerOrigin)
	if elapsed < 0 {
		elapsed = 0
	}
	return frames[(elapsed.Milliseconds()/SpinnerPhase.Milliseconds())%4]
}
func SpinnerWallGlyph(ascii bool) string {
	frames := spinnerGlyphs
	if ascii {
		frames = spinnerASCII
	}
	return frames[(time.Now().UnixMilli()/SpinnerPhase.Milliseconds())%4]
}
