package tui

import (
	"context"
	"errors"
	"fmt"
	"os"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const (
	frameInterval     = 50 * time.Millisecond
	animationInterval = 100 * time.Millisecond
	draftFlushLimit   = 2 * time.Second
)

// runInteractive owns the screen until the user quits or the server stops. The
// caller initializes and finishes the screen.
func runInteractive(ctx context.Context, screen tcell.Screen, connection RequestSender, events <-chan ServerMessage, drafts *DraftWriter, start *startup, timing *FrameTiming) error {
	ticker := time.NewTicker(frameInterval)
	defer ticker.Stop()
	return runInteractiveFrames(ctx, screen, connection, events, drafts, start, timing, ticker.C)
}

// runInteractiveFrames separates frame scheduling from server readiness.
func runInteractiveFrames(ctx context.Context, screen tcell.Screen, connection RequestSender, events <-chan ServerMessage, drafts *DraftWriter, start *startup, timing *FrameTiming, frames <-chan time.Time) error {
	a := newApp(screen, connection, drafts)
	a.startup = start
	a.posted = make(chan func(), 8)
	a.size.Width, a.size.Height = screen.Size()
	screen.EnableMouse(tcell.MouseButtonEvents | tcell.MouseDragEvents | tcell.MouseMotionEvents)
	screen.EnablePaste()
	if tty, ok := screen.Tty(); ok && kittyDetected() {
		a.graphics = &kittyGraphics{out: tty, tmux: os.Getenv("TMUX") != "", pid: os.Getpid()}
		a.state.Images.native = true
		defer a.clearImages()
	}
	if _, err := connection.Send(protocol.InitializeCommand{Version: protocol.Version}); err != nil {
		return err
	}
	terminal := make(chan tcell.Event, 64)
	stop := make(chan struct{})
	defer close(stop)
	go screen.ChannelEvents(terminal, stop)
	var drawn, pressed time.Time // pressed starts a key-to-frame sample
	var waiting time.Time        // the oldest traced server change that is not painted
	ready, busy := false, false  // what the last traced frame showed
	dirty := true
	paint := func() {
		drawing := time.Now()
		protocol.TraceSince(protocol.TraceFrameWait, waiting)
		waiting = time.Time{}
		painted := protocol.Trace(protocol.TraceFramePaint)
		a.draw()
		painted()
		if a.state.Ready && !ready {
			protocol.TraceMark(protocol.TraceReadyShown)
		}
		if busy && !a.state.Busy {
			protocol.TraceMark(protocol.TraceTurnShown)
		}
		ready, busy = a.state.Ready, a.state.Busy
		timing.Draw(time.Since(drawing))
		if !pressed.IsZero() {
			timing.Input(time.Since(pressed))
			pressed = time.Time{}
		}
		drawn, dirty = time.Now(), false
	}
	// Server changes share one frame in each interval. A change after an idle
	// interval shows at once, and a later one shows when the interval ends.
	trailing := time.NewTimer(time.Hour)
	trailing.Stop()
	defer trailing.Stop()
	armed := false
	schedule := func() {
		if !dirty || a.paste != nil || a.done {
			return
		}
		if wait := frameInterval - time.Since(drawn); wait <= 0 {
			paint()
		} else if !armed {
			trailing.Reset(wait)
			armed = true
		}
	}
	for !a.done {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case event, ok := <-terminal:
			if !ok {
				return errors.New("terminal input closed")
			}
			if _, key := event.(*tcell.EventKey); key && timing.Enabled() {
				pressed = time.Now()
			}
			dirty = a.event(event) || dirty
			// Input shows at once. Queued events share one frame.
			if dirty && len(terminal) == 0 && a.paste == nil && !a.done {
				paint()
			}
		case message, ok := <-events:
			if !ok {
				return errors.New("server disconnected")
			}
			before := a.urgent()
			applied := protocol.Trace(protocol.TraceProtocol)
			err := a.server(message)
			applied()
			if err != nil {
				return err
			}
			if protocol.Tracing() && waiting.IsZero() {
				waiting = time.Now()
			}
			dirty = true
			// The initialized session, the end of a turn, and a request for the
			// user do not wait. Each is rare, so bursts keep the frame budget.
			switch after := a.urgent(); {
			case a.paste != nil || a.done:
			case after.ready && !before.ready, before.busy && !after.busy,
				after.asking && !before.asking:
				paint()
			// A queued message would replace this frame at once.
			case len(events) == 0:
				schedule()
			case !armed:
				trailing.Reset(max(0, frameInterval-time.Since(drawn)))
				armed = true
			}
		case apply := <-a.posted:
			apply()
			dirty = true
			schedule()
		case <-trailing.C:
			armed = false
			schedule()
		case now := <-frames:
			if err := connection.FlushPending(); err != nil {
				return err
			}
			persisting := time.Now()
			a.saveDraft(now)
			timing.Persist(time.Since(persisting))
			a.background()
			dirty = a.state.ExpireNotices(now) || dirty
			if (a.state.Busy || a.state.IsCompacting()) && now.Sub(drawn) >= animationInterval {
				dirty = true
			}
			schedule()
		}
	}
	if drafts != nil {
		if err := drafts.SaveDraft(a.editor.ExpandedText()); err != nil {
			return err
		}
		return drafts.Flush(draftFlushLimit)
	}
	return nil
}

// urgentState holds the values whose change must show without a frame delay.
type urgentState struct{ ready, busy, asking bool }

func (a *app) urgent() urgentState {
	s := a.state
	return urgentState{s.Ready, s.Busy, s.Approval != nil || s.Question != nil}
}

// runTerminal runs the interactive client on the process terminal.
func runTerminal(ctx context.Context, connection RequestSender, events <-chan ServerMessage, start *startup) (outcome error) {
	defer func() {
		// A start that never became ready still gets a record.
		if outcome != nil {
			start.finish(startupFailed, nil)
		} else {
			start.finish(startupCancelled, nil)
		}
	}()
	screen, err := newTerminalScreen()
	if err != nil {
		return err
	}
	// The report prints after the screen is restored.
	timing := NewFrameTiming(os.Getenv("SPORE_UI_TIMING") == "1")
	defer func() {
		if report := timing.Summary(); report != nil {
			for _, line := range report.Lines() {
				fmt.Fprintln(os.Stderr, line)
			}
		}
	}()
	if err := screen.Init(); err != nil {
		return err
	}
	defer screen.Fini()
	drafts, err := NewDraftWriter(LoadPersistence())
	if err != nil {
		return err
	}
	defer drafts.Close()
	return runInteractive(ctx, screen, connection, events, drafts, start, timing)
}
