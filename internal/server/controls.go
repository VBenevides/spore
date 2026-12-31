package server

import (
	"errors"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

// delegationTarget resolves a toggle against the last queued or live value.
func (s *Server) delegationTarget(enabled *bool) bool {
	if enabled != nil {
		return *enabled
	}
	if s.pendingDelegation != nil {
		return !*s.pendingDelegation
	}
	return !s.app.Config().DelegationEnabled
}

// handleControls serves session controls and maintenance reads.
func (s *Server) handleControls(id string, command protocol.Command) (bool, error) {
	// changed reports a new snapshot before the reply.
	changed := func() error {
		s.updateSnapshot()
		return s.emitState()
	}
	switch c := command.(type) {
	case protocol.SetDelegationCommand:
		target := s.delegationTarget(c.Enabled)
		if s.isReadOnly() {
			if target {
				return true, errors.New("read-only host inspection does not permit delegation")
			}
			return true, s.sendResult(id, map[string]any{"enabled": false})
		}
		if err := s.app.SetDelegation(target); err != nil {
			return true, err
		}
		if err := changed(); err != nil {
			return true, err
		}
		return true, s.sendResult(id, map[string]any{"enabled": target})
	case protocol.SetFallbackCommand:
		if err := s.app.SetFallback(c.Route); err != nil {
			return true, err
		}
		s.updateSnapshot()
		return true, s.sendResult(id, s.snapshot)
	case protocol.SetSandboxCommand:
		return true, s.setSandbox(id, c)
	case protocol.StatsCommand:
		report, err := s.app.MemoryStats()
		if err != nil {
			return true, err
		}
		return true, s.sendResult(id, report)
	case protocol.ApprovalProfileCommand:
		profile := policy.OpenProfile(s.stateDir())
		return true, s.sendResult(id, map[string]any{"entries": profile.Entries(), "path": profile.Path()})
	case protocol.CleanStorageCommand:
		// Journals with a live owner stay.
		config, current := s.app.Config(), s.sessionID()
		s.offload(id, func() (any, error) {
			var keep *string
			if current != "" {
				keep = &current
			}
			report := harness.Clean(config.StateDir, harness.PolicyFromConfig(&config), keep)
			harness.CleanProjectTmp(config.Workspace, &report)
			return report.JSON(), nil
		})
		return true, nil
	case protocol.ApproveCommand:
		return true, errors.New("no pending approvals; select EXEC only through trusted launch configuration")
	}
	return false, nil
}

func (s *Server) setSandbox(id string, command protocol.SetSandboxCommand) error {
	running, next, configured := s.app.BackendStatus()
	status := func(applied bool) error {
		return s.sendResult(id, map[string]any{"backend": running, "next": next, "configured": configured, "applied": applied})
	}
	if command.Backend == nil && !command.Reset {
		return status(false)
	}
	name := ""
	if command.Backend != nil {
		parsed, ok := harness.ParseBackend(*command.Backend)
		if !ok {
			return errors.New("invalid sandbox backend")
		}
		name = parsed
	}
	undo, err := s.app.SetSandbox(name)
	if err != nil {
		return err
	}
	previous := running
	running, next, configured = s.app.BackendStatus()
	if next == running {
		s.updateSnapshot()
		return status(false)
	}
	session := s.sessionID()
	if s.reopen == nil {
		return errors.Join(errors.New("restart Spore to apply the sandbox backend"), undo())
	}
	if err := s.moveSession(&session, undo); err != nil {
		s.updateSnapshot()
		return err
	}
	running, next, configured = s.app.BackendStatus()
	if err := func() error { s.updateSnapshot(); return s.emitState() }(); err != nil {
		return err
	}
	if err := s.emitStores(); err != nil {
		return err
	}
	return status(running != previous)
}
