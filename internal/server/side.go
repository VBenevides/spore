package server

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"slices"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// sideState is the detached application that answers side questions beside the
// main turn.
type sideState struct {
	open    Reopen
	app     Application
	session string
	events  chan agent.Event
	done    chan error
	cancel  context.CancelCauseFunc
	turn    string
}

// SetSide sets how the server opens a detached application: a new session when
// the identity is nil.
func (s *Server) SetSide(open Reopen) { s.side.open = open }

func (s *Server) sideRunning() bool { return s.side.cancel != nil }

func (s *Server) closeSide() {
	if s.side.app != nil {
		_ = s.side.app.Close()
		s.side.app, s.side.session = nil, ""
	}
}

// takeSide returns the detached application of session, or a new one.
func (s *Server) takeSide(session string) (Application, error) {
	if s.side.open == nil {
		return nil, errors.New("side questions are unavailable")
	}
	if session != "" && s.side.app != nil && s.side.session == session {
		return s.side.app, nil
	}
	var resume *string
	if session != "" {
		if session == s.sessionID() {
			return nil, errors.New("the main session cannot be continued as a detached context")
		}
		records, err := harness.ReadLiveRecords(s.stateDir(), session)
		if err != nil || !slices.ContainsFunc(records, func(record jsontext.Value) bool {
			kind := agent.RecordKind(record)
			return kind == "btw_message" || kind == "btw_pending"
		}) {
			return nil, errors.New("the detached context could not be resumed")
		}
		resume = &session
	}
	s.closeSide()
	app, err := s.side.open(resume)
	if err != nil {
		return nil, err
	}
	if resume == nil {
		// A new side session starts from the context of the caller.
		messages, err := harness.LiveMessages(s.stateDir(), s.sessionID())
		if err == nil {
			err = app.SeedContext(messages)
		}
		if err != nil {
			return nil, errors.Join(errors.New("the current context could not be read"), err, app.Close())
		}
	}
	s.side.app, s.side.session = app, app.SessionID()
	return app, nil
}

func (s *Server) startBtw(ctx context.Context, id string, command protocol.BtwCommand) error {
	if s.sideRunning() {
		return errors.New("a side question is already running")
	}
	session := ""
	if command.Session != nil {
		session = *command.Session
	}
	app, err := s.takeSide(session)
	if err != nil {
		return err
	}
	turn, err := app.BeginTurn()
	if err != nil {
		return err
	}
	run, cancel := context.WithCancelCause(ctx)
	events, done := make(chan agent.Event, 64), make(chan error, 1)
	s.side.events, s.side.done, s.side.cancel, s.side.turn = events, done, cancel, turn
	text := command.Text
	go func() {
		defer close(events)
		returned := false
		err := guard(func() error {
			err := app.RunBtw(run, text, events)
			returned = true
			return err
		})
		if !returned {
			// The client waits for this event.
			select {
			case events <- protocol.TurnFinishedEvent{Status: "failed", Text: panicNotice}:
			case <-time.After(time.Second):
			}
		}
		done <- err
		cancel(nil)
	}()
	return s.sendResult(id, map[string]any{"accepted": true, "turn_id": turn, "detached": true, "session": s.side.session})
}

func guard(run func() error) (err error) {
	defer func() {
		if recover() != nil {
			err = errors.New("task panicked")
		}
	}()
	return run()
}

// forwardSide sends a side event. Page and history events of the side session
// describe a transcript the client does not read.
func (s *Server) forwardSide(event agent.Event) error {
	switch event.(type) {
	case agent.PromptSavedEvent, agent.ContextCommittedEvent, protocol.ContextSizeEvent,
		protocol.SteeringAppliedEvent, protocol.SteeringRejectedEvent:
		return nil
	}
	turn := s.side.turn
	return s.notify(&turn, forwardAgentEvent(event))
}

func (s *Server) finishSide(failure error) error {
	if s.side.events != nil {
		for event := range s.side.events {
			if err := s.forwardSide(event); err != nil {
				return err
			}
		}
	}
	s.side.events, s.side.done, s.side.cancel = nil, nil, nil
	if failure != nil {
		return s.emitCore(nil, protocol.ErrorEvent{Message: failure.Error()})
	}
	return nil
}

// stopSide ends the side question when the server ends.
func (s *Server) stopSide() {
	if s.sideRunning() {
		stopped := errors.New("spore-server stopped")
		s.side.cancel(stopped)
		if s.side.events != nil {
			for range s.side.events {
			}
		}
		// The stop cancels the run, so only a different failure is news.
		if err := <-s.side.done; !errors.Is(err, stopped) && !errors.Is(err, context.Canceled) {
			cleanup.Report(err)
		}
		s.side.events, s.side.done, s.side.cancel = nil, nil, nil
	}
	s.closeSide()
}
