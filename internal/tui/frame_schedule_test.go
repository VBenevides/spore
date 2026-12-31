package tui

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

// frameScreen records each frame and can block like a terminal that is not read.
type frameScreen struct {
	tcell.Screen
	simulation tcell.SimulationScreen
	mu         sync.Mutex
	frames     []string
	times      []time.Time
	block      chan struct{}
}

func (s *frameScreen) Show() {
	s.mu.Lock()
	block := s.block
	s.mu.Unlock()
	if block != nil {
		<-block
	}
	s.Screen.Show()
	cells, _, _ := s.simulation.GetContents()
	var text strings.Builder
	for _, cell := range cells {
		text.WriteString(string(cell.Runes))
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.frames = append(s.frames, text.String())
	s.times = append(s.times, time.Now())
}

func (s *frameScreen) count() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.frames)
}

// shown waits for a frame that holds marker and returns its time.
func (s *frameScreen) shown(t *testing.T, marker string) time.Time {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		s.mu.Lock()
		for i := len(s.frames) - 1; i >= 0; i-- {
			if strings.Contains(s.frames[i], marker) {
				at := s.times[i]
				s.mu.Unlock()
				return at
			}
		}
		s.mu.Unlock()
		time.Sleep(200 * time.Microsecond)
	}
	t.Fatal("no frame shows", marker)
	return time.Time{}
}

type frameClient struct {
	t      *testing.T
	screen *frameScreen
	sender *recordingSender
	events chan ServerMessage
	ticks  chan time.Time
	turn   string
	next   uint64
}

// startFrames runs a ready client that receives no frame tick on its own.
func startFrames(t *testing.T) *frameClient {
	t.Helper()
	base := viewportScreen(t, 100, 30).Screen.(tcell.SimulationScreen)
	for base.HasPendingEvent() {
		base.PollEvent()
	}
	c := &frameClient{
		t: t, screen: &frameScreen{Screen: base, simulation: base},
		sender: &recordingSender{sent: make(chan protocol.Command, 64)},
		events: make(chan ServerMessage, 64), ticks: make(chan time.Time), turn: "t1",
	}
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan error, 1)
	go func() {
		done <- runInteractiveFrames(ctx, c.screen, c.sender, c.events, nil, nil, NewFrameTiming(false), c.ticks)
	}()
	t.Cleanup(func() {
		cancel()
		if err := <-done; !errors.Is(err, context.Canceled) {
			t.Error(err)
		}
	})
	c.send(map[string]any{"result": map[string]any{
		"version": protocol.Version, "state": map[string]any{"session": "s1", "workspace": "/frame-ready"},
	}})
	c.screen.shown(t, "frame-ready")
	return c
}

func (c *frameClient) send(value any) {
	c.t.Helper()
	data, err := json.Marshal(value)
	if err != nil {
		c.t.Fatal(err)
	}
	c.events <- ServerMessage{Frame: data}
}

func (c *frameClient) event(kind protocol.EventKind) {
	c.t.Helper()
	c.next++
	frame, err := protocol.Notification(protocol.Event{Sequence: c.next, TurnID: &c.turn, Kind: kind})
	if err != nil {
		c.t.Fatal(err)
	}
	c.events <- ServerMessage{Frame: frame}
}

// idle waits until the last frame is older than the frame interval. A trailing
// frame can follow the last message by one interval.
func (c *frameClient) idle() { time.Sleep(2*frameInterval + 10*time.Millisecond) }

func TestIdleChangeShowsWithoutFrameDelay(t *testing.T) {
	c := startFrames(t)
	c.event(protocol.TurnStartedEvent{})
	best := time.Hour
	for attempt := range 3 {
		c.idle()
		marker := fmt.Sprintf("answer-%d", attempt)
		sent := time.Now()
		c.event(protocol.TextDeltaEvent{Text: marker + " "})
		best = min(best, c.screen.shown(t, marker).Sub(sent))
	}
	limit := 5 * time.Millisecond
	if raceEnabled {
		limit *= 5 // the race detector makes a draw much slower
	}
	if best > limit {
		t.Fatal("an idle change waited", best)
	}
	// The final answer does not wait, even right after another frame.
	c.event(protocol.TextDeltaEvent{Text: "partial "})
	sent := time.Now()
	c.event(protocol.TurnFinishedEvent{Status: "completed", Text: "final-answer"})
	if delay := c.screen.shown(t, "final-answer").Sub(sent); delay > frameInterval/2 {
		t.Fatal("the final answer waited", delay)
	}
}

// E1 and E4: a burst keeps the frame rate, and a cancel in it shows.
func TestBurstKeepsTheFrameRate(t *testing.T) {
	c := startFrames(t)
	c.event(protocol.TurnStartedEvent{})
	c.idle()
	before, started := c.screen.count(), time.Now()
	for i := range 3000 {
		c.event(protocol.TextDeltaEvent{Text: "word "})
		if i%300 == 0 {
			time.Sleep(10 * time.Millisecond)
		}
	}
	c.event(protocol.TextDeltaEvent{Text: "burst-end "})
	c.screen.shown(t, "burst-end")
	frames, limit := c.screen.count()-before, int(time.Since(started)/frameInterval)+2
	if frames > limit {
		t.Fatalf("%d frames, limit %d", frames, limit)
	}
	for range 500 {
		c.event(protocol.TextDeltaEvent{Text: "more "})
	}
	c.event(protocol.TurnFinishedEvent{Status: "cancelled", Text: "cancel-marker"})
	c.screen.shown(t, "cancel-marker")
}

// E2: nothing paints while a paste is in progress.
func TestPasteHoldsServerFrames(t *testing.T) {
	c := startFrames(t)
	c.event(protocol.TurnStartedEvent{})
	c.idle()
	screen := c.screen.simulation
	if err := screen.PostEvent(tcell.NewEventPaste(true)); err != nil {
		t.Fatal(err)
	}
	time.Sleep(20 * time.Millisecond)
	before := c.screen.count()
	c.event(protocol.TextDeltaEvent{Text: "held-text "})
	c.idle()
	c.event(protocol.TurnFinishedEvent{Status: "completed", Text: "held-final"})
	c.ticks <- time.Now()
	c.idle()
	if c.screen.count() != before {
		t.Fatal("painted during a paste")
	}
	if err := screen.PostEvent(tcell.NewEventPaste(false)); err != nil {
		t.Fatal(err)
	}
	c.screen.shown(t, "held-final")
}

// E3: a terminal that is not read stops the loop, so no frames pile up.
func TestBlockedTerminalAddsNoBacklog(t *testing.T) {
	c := startFrames(t)
	c.event(protocol.TurnStartedEvent{})
	c.idle()
	block := make(chan struct{})
	release := sync.OnceFunc(func() { close(block) })
	t.Cleanup(release) // a failed check must not leave the loop blocked
	c.screen.mu.Lock()
	c.screen.block = block
	c.screen.mu.Unlock()
	before := c.screen.count()
	c.event(protocol.TextDeltaEvent{Text: "first "})
	time.Sleep(20 * time.Millisecond)
	for range cap(c.events) {
		c.event(protocol.TextDeltaEvent{Text: "queued "})
	}
	c.idle()
	if len(c.events) != cap(c.events) {
		t.Fatal("the blocked loop consumed messages", len(c.events))
	}
	c.screen.mu.Lock()
	c.screen.block = nil
	c.screen.mu.Unlock()
	release()
	c.screen.shown(t, "queued")
	c.idle()
	if frames := c.screen.count() - before; frames > 3 {
		t.Fatal("frames piled up", frames)
	}
}

// E5: an idle session paints nothing and arms no timer of its own.
func TestIdleSessionPaintsNothing(t *testing.T) {
	c := startFrames(t)
	c.idle()
	before := c.screen.count()
	time.Sleep(6 * frameInterval)
	if after := c.screen.count(); after != before {
		t.Fatal("idle frames", after-before)
	}
}
