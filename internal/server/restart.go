package server

import (
	"encoding/json/jsontext"
	"slices"

	"github.com/VBenevides/spore/internal/protocol"
)

// Reload reads the saved configuration for the next Reopen. saved holds the
// values that must also replace launch flags. The returned function restores
// the previous configuration.
type Reload func(saved map[string]jsontext.Value) (func(), error)

// SetReload sets how a restart reads the saved configuration.
func (s *Server) SetReload(reload Reload) { s.reload = reload }

func (s *Server) queueRestartKey(key string) {
	if !slices.Contains(s.restartKeys, key) {
		s.restartKeys = append(s.restartKeys, key)
	}
}

func (s *Server) queueRestart(update protocol.SettingsUpdate) {
	for _, key := range []string{"agent_backend", "sandbox_ssh_agent"} {
		if value, ok := update.Changes[key]; ok {
			if s.restartSaved == nil {
				s.restartSaved = map[string]jsontext.Value{}
			}
			s.restartSaved[key] = value.Clone()
		}
	}
	for _, key := range protocol.RestartKeys(update.Changes) {
		// Clearing a pin applies to the live application.
		if key != "pinned_model" || string(update.Changes[key]) != "null" {
			s.queueRestartKey(key)
		}
	}
}

// restartIfDue replaces the application once no turn and no job uses it.
func (s *Server) restartIfDue() error {
	if len(s.restartKeys) == 0 || s.running || s.sideRunning() || s.compaction != nil || s.loginActive() || s.host.execs > 0 || s.reload == nil || s.reopen == nil || s.app == nil {
		return nil
	}
	session := s.sessionID()
	if jobs := s.app.Jobs(); jobs != nil {
		listed, err := jobs.List(session)
		if err != nil || slices.ContainsFunc(listed, func(job protocol.JobSummary) bool { return job.Status == protocol.JobRunning }) {
			return nil
		}
	}
	keys := s.restartKeys
	s.restartKeys = nil
	saved := s.restartSaved
	s.restartSaved = nil
	undo, err := s.reload(saved)
	if err != nil {
		return s.emitCore(nil, protocol.ErrorEvent{Message: "the saved settings were not applied: " + err.Error()})
	}
	if err := s.emitCore(nil, protocol.RestartingEvent{Keys: keys}); err != nil {
		return err
	}
	// Clients count the events after a restart from one, as they do for the
	// replaced Rust process.
	s.sequence.Store(0)
	// The side session reopens with the new settings.
	s.closeSide()
	failure := s.replaceApplication(&session, func() error { undo(); return nil })
	if s.app == nil {
		return failure
	}
	if failure != nil {
		if err := s.emitCore(nil, protocol.ErrorEvent{Message: "the saved settings were not applied: " + failure.Error()}); err != nil {
			return err
		}
	}
	s.updateSnapshot()
	// The client initializes again, as it does after the Rust server restarts.
	s.initial = false
	return s.emitCore(nil, protocol.RestartedEvent{})
}
