package tui

import (
	"context"
	"encoding/json/v2"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

type startupObservedScreen struct {
	tcell.Screen
	simulation tcell.SimulationScreen
	painted    chan struct{}
}

func (s *startupObservedScreen) Show() {
	s.Screen.Show()
	cells, _, _ := s.simulation.GetContents()
	var text strings.Builder
	for _, cell := range cells {
		text.WriteString(string(cell.Runes))
	}
	if strings.Contains(text.String(), "startup-ready-marker") {
		select {
		case s.painted <- struct{}{}:
		default:
		}
	}
}

func TestInitializedSessionPaintsWithoutFrameTick(t *testing.T) {
	base := viewportScreen(t, 120, 30).Screen.(tcell.SimulationScreen)
	for base.HasPendingEvent() {
		base.PollEvent()
	}
	screen := &startupObservedScreen{Screen: base, simulation: base, painted: make(chan struct{}, 1)}
	sender := &recordingSender{sent: make(chan protocol.Command, 16)}
	events := make(chan ServerMessage, 1)
	// No frame tick is delivered. Only server readiness can show the session.
	frames := make(chan time.Time)
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	done := make(chan error, 1)
	go func() {
		done <- runInteractiveFrames(ctx, screen, sender, events, nil, nil, NewFrameTiming(false), frames)
	}()
	defer func() {
		cancel()
		if err := <-done; !errors.Is(err, context.Canceled) && !errors.Is(err, context.DeadlineExceeded) {
			t.Error(err)
		}
	}()
	if _, ok := (<-sender.sent).(protocol.InitializeCommand); !ok {
		t.Fatal("missing initialize")
	}
	result, err := json.Marshal(map[string]any{"result": map[string]any{
		"version": protocol.Version,
		"state":   map[string]any{"session": "PerfInit1", "workspace": "/startup-ready-marker"},
	}})
	if err != nil {
		t.Fatal(err)
	}
	events <- ServerMessage{Frame: result}
	select {
	case <-screen.painted:
	case <-ctx.Done():
		t.Fatal("initialized session waited for a frame tick")
	}
}
