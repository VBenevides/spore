package tui

import (
	"sync/atomic"
	"testing"
	"time"
)

func TestLatestKeepsOneJobAndIgnoresStaleResults(t *testing.T) {
	release := make(chan struct{})
	var calls atomic.Int64
	worker := NewLatest(func(key uint32) uint32 {
		calls.Add(1)
		<-release
		return key
	})
	now := time.Now()
	worker.Update(1, time.Second, now)
	for range 100 {
		worker.Update(2, time.Second, now)
	}
	if _, ok := worker.Value(2); ok {
		t.Fatal("value before worker finished")
	}
	close(release)
	limit := time.Now().Add(2 * time.Second)
	for worker.pending {
		if !time.Now().Before(limit) {
			t.Fatal("worker stalled")
		}
		worker.Poll(now)
		time.Sleep(time.Millisecond)
	}
	if _, ok := worker.Value(1); ok {
		t.Fatal("stale result kept")
	}
	if _, ok := worker.Value(2); ok {
		t.Fatal("queued result appeared without next job")
	}
	if calls.Load() != 1 {
		t.Fatal("calls", calls.Load())
	}
	worker.Update(2, time.Second, now)
	limit = time.Now().Add(2 * time.Second)
	var value uint32
	var ok bool
	for {
		if value, ok = worker.Value(2); ok {
			break
		}
		if !time.Now().Before(limit) {
			t.Fatal("missing value")
		}
		worker.Poll(now)
		time.Sleep(time.Millisecond)
	}
	if value != 2 || calls.Load() != 2 {
		t.Fatal(value, calls.Load())
	}
	worker.Clear()
	if _, ok = worker.Value(2); ok {
		t.Fatal("clear kept value")
	}
}

func TestLatestCachesIdleAndRefreshFailure(t *testing.T) {
	var calls atomic.Int64
	worker := NewLatest(func(_ uint8) int64 { return calls.Add(1) })
	idle, gap := time.Minute, 750*time.Millisecond
	start := time.Now()
	settle := func(now time.Time) {
		worker.Update(1, idle, now)
		limit := time.Now().Add(2 * time.Second)
		for worker.pending {
			if !time.Now().Before(limit) {
				t.Fatal("worker stalled")
			}
			worker.Poll(now)
			time.Sleep(time.Millisecond)
		}
	}
	settle(start)
	for second := 1; second < 60; second++ {
		settle(start.Add(time.Duration(second) * time.Second))
	}
	if calls.Load() != 1 {
		t.Fatal("idle reran", calls.Load())
	}
	if d := worker.Deadline(start); d == nil || d.Sub(start) != idle {
		t.Fatal("idle deadline", d)
	}
	worker.Expire(gap)
	if d := worker.Deadline(start); d == nil || d.Sub(start) != gap {
		t.Fatal("expired deadline", d)
	}
	settle(start.Add(500 * time.Millisecond))
	if calls.Load() != 1 {
		t.Fatal("expired too early", calls.Load())
	}
	settle(start.Add(gap))
	if calls.Load() != 2 {
		t.Fatal("expire did not rerun", calls.Load())
	}
	fail := NewLatest(func(_ uint8) int { return -1 })
	fail.Update(1, gap, start)
	limit := time.Now().Add(2 * time.Second)
	var ok bool
	for {
		if value, present := fail.Value(1); present && value == -1 {
			ok = true
			break
		}
		if !time.Now().Before(limit) {
			t.Fatal("failure result missing")
		}
		fail.Poll(start)
		time.Sleep(time.Millisecond)
	}
	if !ok || fail.pending || fail.Deadline(start) == nil || fail.Deadline(start).Sub(start) != gap {
		t.Fatal("failure cached incorrectly")
	}
}

func TestFrameTimingAndRedraw(t *testing.T) {
	disabled := NewFrameTiming(false)
	disabled.Input(time.Millisecond)
	if disabled.Summary() != nil || disabled.Enabled() {
		t.Fatal("disabled recorder")
	}
	rec := NewFrameTiming(true)
	for _, value := range []int{40, 1, 2, 3, 4, 5, 6, 7, 8, 9} {
		rec.Input(time.Duration(value) * time.Millisecond)
	}
	report := rec.Summary()
	if report == nil || report.Input.Samples != 10 || report.Input.P50 != 5*time.Millisecond || report.Input.P95 != 40*time.Millisecond || report.Draw.Samples != 0 {
		t.Fatal(report)
	}
	lines := report.Lines()
	if lines[0] != "ui-timing stage=input samples=10 p50_ms=5.000 p95_ms=40.000 max_ms=40.000" {
		t.Fatal(lines[0])
	}
	bounded := NewFrameTiming(true)
	bounded.Input(time.Millisecond)
	for range MaxTimingSamples + 10 {
		bounded.Draw(time.Millisecond)
	}
	if bounded.Summary().Draw.Samples != MaxTimingSamples || bounded.Summary().Input.Samples != 1 {
		t.Fatal("timing bound")
	}
	var redraw Redraw
	now := time.Unix(10, 0)
	if d := redraw.Deadline(now, false); d == nil || !d.Equal(now) {
		t.Fatal("first frame deadline")
	}
	redraw.Drawn(now)
	redraw.InputChanged()
	if d := redraw.Deadline(now.Add(time.Millisecond), false); d == nil || d.Sub(now) != 16*time.Millisecond {
		t.Fatal("input deadline", d)
	}
	redraw.Drawn(now)
	redraw.Changed()
	if d := redraw.Deadline(now, false); d == nil || d.Sub(now) != 33*time.Millisecond {
		t.Fatal("change deadline", d)
	}
	redraw.Drawn(now)
	if d := redraw.Deadline(now, true); d == nil || d.Sub(now) != 250*time.Millisecond {
		t.Fatal("active deadline", d)
	}
	redraw.Drawn(now)
	if redraw.Deadline(now, false) != nil || redraw.Ready(now.Add(time.Hour), false) {
		t.Fatal("idle deadline")
	}
	var size *[2]int
	if !Resized(&size, [2]int{80, 24}) || Resized(&size, [2]int{80, 24}) || !Resized(&size, [2]int{120, 24}) {
		t.Fatal("resize detection")
	}
	origin := spinnerOrigin
	if SpinnerGlyph(origin, false) != "◐" || SpinnerGlyph(origin.Add(SpinnerPhase), false) != "◓" || SpinnerGlyph(origin.Add(4*SpinnerPhase), false) != "◐" || SpinnerGlyph(origin.Add(SpinnerPhase), true) != "/" {
		t.Fatal("spinner frames")
	}
}
