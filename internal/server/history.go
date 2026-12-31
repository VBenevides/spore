package server

import (
	"errors"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// journalHolder is an application that can hand over its loaded journal.
type journalHolder interface {
	LoadedRecords(path string) (harness.LoadedJournal, bool)
}

var _ journalHolder = (*harness.Application)(nil)

// loadedRecords follows the application across session switches.
func (s *Server) loadedRecords(path string) (harness.LoadedJournal, bool) {
	if holder, ok := s.app.(journalHolder); ok {
		return holder.LoadedRecords(path)
	}
	return harness.LoadedJournal{}, false
}

// handleHistory serves transcript pages and favorites, also during a turn.
func (s *Server) handleHistory(id string, command protocol.Command) (bool, error) {
	reply := func(value map[string]any, err error) (bool, error) {
		if err != nil {
			return true, err
		}
		return true, s.sendHistory(id, value)
	}
	switch c := command.(type) {
	case protocol.ReadInteractionCommand:
		// A named session is a page that an independent agent writes.
		session := s.sessionID()
		if c.Session != nil && *c.Session != "" {
			session = *c.Session
		}
		if !protocol.ValidDisplaySession(session) {
			return true, errors.New("invalid session identity")
		}
		done, err := reply(s.history.Read(s.stateDir(), session, c.Index, c.Direction, c.Offset, c.Tail))
		s.trimAfterRead()
		return done, err
	case protocol.ReadFavoriteCommand:
		if c.Session != s.sessionID() {
			return true, errors.New("stale favorite session identity")
		}
		return reply(s.history.Favorite(s.stateDir(), c.Session, c.PromptID, c.Direction))
	case protocol.SetFavoriteCommand:
		value, err := s.app.SetFavorite(c.FavoriteUpdate)
		if err != nil {
			return true, err
		}
		s.updateSnapshot()
		return true, s.sendResult(id, value)
	}
	return false, nil
}

// sendHistory sends stored text, which needs no new secret scan.
func (s *Server) sendHistory(id string, value any) error {
	frame, err := protocol.Result(id, value)
	if err != nil {
		return err
	}
	return s.enqueue(outFrame{data: append(frame, '\n'), history: true})
}

// trimAfterRead returns free pages after a read from disk. A running turn or
// compaction is never trimmed, because its own buffers are live.
func (s *Server) trimAfterRead() bool {
	if s.running || s.compacting {
		return false
	}
	return harness.ReleaseFreeMemoryThrottled(&s.lastTrim, time.Since(s.started))
}
