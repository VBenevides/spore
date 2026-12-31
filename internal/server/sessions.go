package server

import (
	"errors"
	"maps"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// Reopen opens a new application for a session with another sandbox backend.
type Reopen func(resume *string) (Application, error)

// Slow reads beyond this count wait, which pushes back on the client.
const maxLookups = 4

var errSessionLost = errors.New("the previous session could not be reopened")

// SetReopen sets how the server replaces its application.
func (s *Server) SetReopen(reopen Reopen) { s.reopen = reopen }

// switchSession moves to id, or to a new session when id is nil.
func (s *Server) switchSession(id *string) error { return s.moveSession(id, nil) }

// moveSession runs undo before it reopens the previous session.
func (s *Server) moveSession(id *string, undo func() error) error {
	if id != nil {
		endStartGCTarget() // a saved history is loaded
	}
	if !s.app.BackendChanges(id) {
		return s.app.SwitchSession(id)
	}
	if s.reopen == nil {
		return errors.New("this session uses another sandbox backend; restart Spore to resume it")
	}
	return s.replaceApplication(id, undo)
}

// replaceApplication closes the application and opens id in a new one. A
// failure runs undo and reopens the current session.
func (s *Server) replaceApplication(id *string, undo func() error) error {
	previous := s.sessionID()
	if err := s.app.Close(); err != nil {
		return err
	}
	next, err := s.reopen(id)
	if err != nil {
		if undo != nil {
			err = errors.Join(err, undo())
		}
		restored, restoreErr := s.reopen(&previous)
		if restoreErr != nil {
			s.app = nil
			return errors.Join(errSessionLost, err, restoreErr)
		}
		next = restored
	}
	s.app = next
	s.watch()
	if s.proxy != nil {
		s.proxy.app = next
	}
	return err
}

func (s *Server) handleSession(id string, command protocol.Command) (bool, error) {
	current := func(session string) error {
		if session != s.sessionID() {
			return errors.New("stale session identity")
		}
		return nil
	}
	switching := func(session *string) error {
		if err := s.switchSession(session); err != nil {
			s.updateSnapshot()
			return err
		}
		s.updateSnapshot()
		if err := s.sendResult(id, s.snapshot); err != nil {
			return err
		}
		return s.emitStores() // the board and jobs belong to the new session
	}
	branch := func(session string, page uint64, label *string) error {
		if err := current(session); err != nil {
			return err
		}
		fork, err := s.app.BranchSession(page, label)
		s.updateSnapshot()
		if err != nil {
			return err
		}
		s.snapshot = maps.Clone(s.snapshot)
		s.snapshot["branch"] = map[string]any{
			"session": fork.Session, "source": fork.Source, "page": fork.Page, "prompt_id": fork.PromptID,
			"records": fork.Records, "label": fork.Label, "tools_replayed": false,
		}
		if err := s.emitState(); err != nil {
			return err
		}
		return s.sendResult(id, s.snapshot)
	}
	switch c := command.(type) {
	case protocol.NewSessionCommand:
		return true, switching(nil)
	case protocol.ResumeCommand:
		return true, switching(&c.Session)
	case protocol.BranchSessionCommand:
		return true, branch(c.Session, c.Page, c.Name)
	case protocol.RewindSessionCommand:
		label := "rewind"
		return true, branch(c.Session, c.Page, &label)
	case protocol.DeleteSessionCommand:
		if c.Session != s.sessionID() {
			return true, errors.New("stale delete session identity")
		}
		target := c.Session
		if c.Target != nil {
			target = *c.Target
		}
		if err := s.app.DeleteSession(target); err != nil {
			return true, err
		}
		s.updateSnapshot()
		reply := maps.Clone(s.snapshot)
		reply["trashed"] = target
		return true, s.sendResult(id, reply)
	case protocol.RestoreSessionCommand:
		if s.isReadOnly() {
			return true, errors.New("read-only host inspection does not allow session restoration")
		}
		config := s.app.Config()
		if err := harness.RestoreSession(&config, c.Session); err != nil {
			return true, err
		}
		return true, s.sendResult(id, map[string]any{"restored": c.Session})
	case protocol.SessionTreeCommand:
		if err := current(c.Session); err != nil {
			return true, err
		}
		state, running := s.stateDir(), s.running
		s.offload(id, func() (any, error) { return harness.SessionTree(state, c.Session, running) })
		return true, nil
	case protocol.ListSessionsCommand, protocol.ListSessionTrashCommand:
		config, session := s.app.Config(), s.sessionID()
		_, trash := command.(protocol.ListSessionTrashCommand)
		s.offload(id, func() (any, error) {
			return map[string]any{"sessions": harness.ListSessions(&config, session, trash)}, nil
		})
		return true, nil
	}
	return false, nil
}

// offload answers a read that can be slow without blocking the request loop.
func (s *Server) offload(id string, read func() (any, error)) {
	s.lookupSlots <- struct{}{}
	s.lookups.Add(1)
	go func() {
		defer func() { <-s.lookupSlots; s.lookups.Done() }()
		value, err := func() (value any, err error) {
			defer func() {
				if recover() != nil {
					err = errors.New("task panicked")
				}
			}()
			return read()
		}()
		// A stalled consumer is detected by the request loop's own writes.
		if err != nil {
			_ = s.sendError(&id, -32000, err.Error())
		} else if err := s.sendResult(id, value); err != nil && !errors.Is(err, errConsumerStalled) {
			_ = s.sendError(&id, -32000, err.Error())
		}
	}()
}
