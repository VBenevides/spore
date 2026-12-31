package server

import (
	"context"
	"errors"
	"fmt"
	"maps"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

// Deferred writes are bounded so a long turn cannot grow the queue.
const maxDeferredWrites = 64

const selectionQueued = "Selection queued for the next interaction. The current turn is unchanged."

var errReadOnlyWrite = errors.New("read-only host inspection does not allow credential or model writes")

// handleDuringTurn takes the commands that must not run as they do while idle.
// It reports false for a command that is safe beside a running turn. A command
// that is not listed is checked here by name, so a new one must be classified.
func (s *Server) handleDuringTurn(id string, command protocol.Command) (bool, error) {
	switch c := command.(type) {
	case protocol.SetModeCommand:
		mode, ok := policy.ParseMode(c.Mode)
		if !ok {
			return true, errors.New("mode must be plan or exec")
		}
		// Save first, so a failed save leaves the running turn unchanged.
		if err := s.app.SaveControl("mode", string(mode)); err != nil {
			return true, err
		}
		if err := s.app.SetModeLive(c.Mode); err != nil {
			return true, err
		}
		if err := s.deferWrite(func() error { return s.app.SetMode(c.Mode) }); err != nil {
			return true, err
		}
		if err := s.patchSnapshot("mode", c.Mode); err != nil {
			return true, err
		}
		return true, s.sendResult(id, map[string]any{"mode": c.Mode, "deferred": false})
	case protocol.SetApprovalPolicyCommand:
		if c.Mode == nil {
			return true, s.sendResult(id, map[string]any{"approval_policy": s.snapshot["approval_policy"]})
		}
		applied, err := s.app.SetApprovalPolicyLive(*c.Mode)
		if err != nil {
			return true, err
		}
		mode := *c.Mode
		if err := s.deferWrite(func() error { return s.app.SetApprovalPolicy(&mode) }); err != nil {
			return true, err
		}
		if applied {
			if err := s.patchSnapshot("approval_policy", mode); err != nil {
				return true, err
			}
		}
		return true, s.sendResult(id, map[string]any{"approval_policy": mode, "deferred": !applied})
	case protocol.SetSandboxCommand:
		if c.Backend == nil && !c.Reset {
			return false, nil
		}
	case protocol.SetDelegationCommand:
		if s.isReadOnly() {
			return false, nil // answered without a change
		}
		target := s.delegationTarget(c.Enabled)
		if maximum := s.app.Config().MaxSubagents; target && (maximum < 1 || maximum > 8) {
			return true, errors.New("max_subagents must be 1 through 8 for delegation")
		}
		if err := s.app.SaveControl("delegation_enabled", target); err != nil {
			return true, err
		}
		if err := s.deferWrite(func() error { return s.app.SetDelegation(target) }); err != nil {
			return true, err
		}
		s.pendingDelegation = &target
		return true, s.sendResult(id, map[string]any{"enabled": target, "deferred": true})
	case protocol.SetFallbackCommand:
		if err := s.app.SaveFallback(c.Route); err != nil {
			return true, err
		}
		if err := s.deferWrite(func() error { return s.app.SetFallback(c.Route) }); err != nil {
			return true, err
		}
		reply := maps.Clone(s.snapshot)
		reply["deferred"] = true
		return true, s.sendResult(id, reply)
	case protocol.SetAdhdCommand:
		if err := s.app.SaveControl("adhd", c.Enabled); err != nil {
			return true, err
		}
		if err := s.deferWrite(func() error { return s.app.SetADHD(c.Enabled) }); err != nil {
			return true, err
		}
		reply := maps.Clone(s.snapshot)
		reply["deferred"] = true
		return true, s.sendResult(id, reply)
	case protocol.ApplySettingsCommand:
		if len(s.deferred) >= maxDeferredWrites {
			return true, errDeferredFull
		}
		if _, err := s.app.SaveSettings(c.Update); err != nil {
			return true, err
		}
		s.deferred = append(s.deferred, func() error { return s.app.ApplySavedSettings(c.Update) })
		s.queueRestart(c.Update)
		s.cancelDisabledInstalls(c.Update)
		reply, err := s.deferredSettingsReply(c.Update)
		if err != nil {
			return true, err
		}
		return true, s.sendResult(id, reply)
	}
	switch command.Method() {
	case "goal_set", "goal_select":
		return true, errors.New("a turn is active; cancel or wait before changing the goal")
	case "set_yolo":
		return true, errors.New("end the active turn before switching YOLO")
	case "new_session", "resume", "delete_session", "branch_session", "rewind_session", "compact",
		"request", "logout_account", "add_model", "remove_model",
		"set_thinking", "set_sandbox", "stats", "login", "login_complete", "login_endpoint":
		return true, errors.New("wait for the active turn before using this command")
	}
	return false, nil
}

var errDeferredFull = errors.New("too many changes are queued; wait for the active turn")

func (s *Server) deferWrite(write func() error) error {
	if len(s.deferred) >= maxDeferredWrites {
		return errDeferredFull
	}
	s.deferred = append(s.deferred, write)
	return nil
}

// patchSnapshot reports a value that changed inside the running turn.
func (s *Server) patchSnapshot(key string, value any) error {
	s.snapshot = maps.Clone(s.snapshot)
	s.snapshot[key] = value
	return s.emitState()
}

const maxPendingSelections = 32

// queueSelection holds a model or account selection that arrives during a turn,
// or behind an earlier held one. The next prompt applies them in order.
func (s *Server) queueSelection(id string, command protocol.Command) (bool, error) {
	switch command.(type) {
	case protocol.SelectModelCommand, protocol.SelectAccountCommand:
	default:
		return false, nil
	}
	if !s.running && len(s.selections) == 0 {
		return false, nil
	}
	if s.isReadOnly() {
		return true, errReadOnlyWrite
	}
	if len(s.selections) >= maxPendingSelections {
		return true, errors.New("pending selection queue is full; wait for the next interaction")
	}
	s.selections = append(s.selections, command)
	return true, s.sendResult(id, map[string]any{"deferred": true, "message": selectionQueued})
}

// applySelections applies the held selections before a prompt starts. A failed
// selection is dropped, and the later ones stay held.
func (s *Server) applySelections() error {
	if len(s.selections) == 0 {
		return nil
	}
	for len(s.selections) > 0 {
		command := s.selections[0]
		s.selections = s.selections[1:]
		var err error
		switch c := command.(type) {
		case protocol.SelectModelCommand:
			err = s.app.SelectModel(c.Provider, c.Model)
		case protocol.SelectAccountCommand:
			err = harness.SelectAccount(s.stateDir(), c.Provider, c.AccountID)
		}
		if err != nil {
			s.updateSnapshot()
			return fmt.Errorf("pending selection failed; interaction not started: %w", err)
		}
	}
	s.updateSnapshot()
	if err := s.emitState(); err != nil {
		return err
	}
	listed, err := harness.ListAccountSummaries(s.stateDir(), nil)
	if err != nil {
		return err
	}
	return s.emitCore(nil, protocol.AccountsStateEvent{Accounts: listed})
}

// applyDeferred runs the queued writes in order once no turn owns the session.
func (s *Server) applyDeferred() error {
	var failures []error
	for _, write := range s.deferred {
		failures = append(failures, write())
	}
	s.deferred, s.pendingDelegation = nil, nil
	return errors.Join(failures...)
}

// finishTurn restores the idle state and starts what follows the turn. The
// terminal event, if it arrived, is reported after the task ended. A nil
// received result is read after the remaining events, so the task cannot block.
func (s *Server) finishTurn(ctx context.Context, events *chan agent.Event, finished *chan promptDone, terminal agent.Event, received *promptDone) error {
	var remaining []agent.Event
	if terminal != nil {
		remaining = append(remaining, terminal)
	}
	if *events != nil {
		for event := range *events {
			remaining = append(remaining, event)
		}
	}
	if received == nil {
		value := <-*finished
		received = &value
	}
	result := *received
	for _, event := range remaining {
		if err := s.emitTurn(event); err != nil {
			return err
		}
	}
	*events, *finished = nil, nil
	s.running, s.cancel = false, nil
	withdrawn, err := s.finishTurnState(result)
	if err != nil {
		return err
	}
	previous := s.snapshot
	// A compaction keeps the queued changes until it commits.
	var deferredErr error
	// Clients must see queued changes, a new route and removed pages.
	changed := withdrawn
	if s.compaction == nil {
		changed = changed || len(s.deferred) > 0
		deferredErr = s.applyDeferred()
	}
	s.updateSnapshot()
	for _, failure := range []error{deferredErr, result.err} {
		if failure != nil {
			if err := s.emitCore(nil, protocol.ErrorEvent{Message: failure.Error()}); err != nil {
				return err
			}
		}
	}
	if changed || routeChanged(previous, s.snapshot) {
		if err := s.emitState(); err != nil {
			return err
		}
	}
	if err := s.emitJobs(true); err != nil {
		return err
	}
	return s.afterTurn(ctx, result, previous, events, finished)
}
