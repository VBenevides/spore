package server

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

const queuedForCompaction = "Queued for after compaction and the current interaction finish."

var errCompacting = errors.New("compaction is in progress; cancel or wait")

// compaction is the one manual compaction of the server. Its report waits until
// no turn runs.
type compaction struct {
	id      string
	started time.Time
	cancel  context.CancelFunc
	events  chan agent.Event
	done    chan harness.CompactionReport
	report  *harness.CompactionReport
}

func (s *Server) compactionEvents() chan agent.Event {
	if s.compaction == nil {
		return nil
	}
	return s.compaction.events
}

func (s *Server) compactionDone() chan harness.CompactionReport {
	if s.compaction == nil {
		return nil
	}
	return s.compaction.done
}

func (s *Server) compactionStage(active bool, stage string) error {
	return s.emitCore(nil, protocol.ContextCompactionEvent{Active: active, Stage: &stage})
}

func (s *Server) startCompaction(ctx context.Context, id string) error {
	if s.app == nil {
		return errors.New("application unavailable")
	}
	if err := s.compactionStage(true, "preparing"); err != nil {
		return err
	}
	job, err := s.app.CompactionJob()
	if err != nil {
		return errors.Join(err, s.compactionStage(false, "complete"))
	}
	run, cancel := context.WithCancel(ctx)
	current := &compaction{
		id: id, started: time.Now(), cancel: cancel,
		events: make(chan agent.Event, 64), done: make(chan harness.CompactionReport, 1),
	}
	s.compaction, s.compacting = current, true
	go func() {
		defer cancel()
		report := job.Run(run, current.events)
		close(current.events)
		current.done <- report
	}()
	return nil
}

func (s *Server) forwardCompaction(event agent.Event) error {
	return s.emitCore(nil, forwardAgentEvent(event))
}

func (s *Server) receiveReport(report harness.CompactionReport) error {
	if events := s.compaction.events; events != nil {
		for event := range events {
			if err := s.forwardCompaction(event); err != nil {
				return err
			}
		}
	}
	s.compaction.events, s.compaction.done = nil, nil
	s.compaction.report = &report
	return nil
}

// finishCompactionIfReady commits a report when nothing else owns the session.
func (s *Server) finishCompactionIfReady() error {
	current := s.compaction
	if current == nil || current.report == nil || s.running || s.loginActive() {
		return nil
	}
	s.compaction, s.compacting = nil, false
	outcome, failure := s.app.CommitCompaction(*current.report)
	if err := s.compactionStage(false, "complete"); err != nil {
		return err
	}
	if usage := current.report.Usage(); len(usage) > 0 {
		report := protocol.CompactionReportEvent{ElapsedMS: uint64(time.Since(current.started).Milliseconds())}
		for _, entry := range usage {
			report.InputTokens += entry.InputTokens
			report.OutputTokens += entry.OutputTokens
			report.CacheReadTokens += entry.CacheReadTokens
		}
		if err := s.emitCore(nil, report); err != nil {
			return err
		}
	}
	deferred := s.applyDeferred()
	s.updateSnapshot()
	if err := s.publishCompaction(current.id, outcome, failure); err != nil {
		return err
	}
	if deferred != nil {
		if err := s.emitCore(nil, protocol.ErrorEvent{Message: deferred.Error()}); err != nil {
			return err
		}
		return s.emitState()
	}
	return nil
}

func (s *Server) publishCompaction(id string, outcome harness.CompactionOutcome, failure error) error {
	notice := func(message string) error { return s.emitCore(nil, protocol.NoticeEvent{Message: message}) }
	switch {
	case failure != nil:
		return s.sendError(&id, -32000, failure.Error())
	case outcome.Projected:
		if err := notice("Context compacted."); err != nil {
			return err
		}
		if tokens, ok := s.snapshot["context_used"].(uint64); ok {
			if err := s.emitCore(nil, protocol.ContextSizeEvent{Tokens: tokens, Estimated: true}); err != nil {
				return err
			}
		}
		if err := s.emitState(); err != nil {
			return err
		}
		return s.sendResult(id, map[string]any{"compacted": true, "projected": true})
	case outcome.Compacted:
		if err := s.emitCore(nil, protocol.ContextArchivedEvent{Through: outcome.Through}); err != nil {
			return err
		}
		if err := notice(fmt.Sprintf("Context compacted through page %d.", outcome.Through)); err != nil {
			return err
		}
		if err := s.emitState(); err != nil {
			return err
		}
		return s.sendResult(id, map[string]any{"compacted": true, "through": outcome.Through, "active_from": outcome.ActiveFrom})
	}
	if err := notice("No older interaction to compact."); err != nil {
		return err
	}
	return s.sendResult(id, map[string]any{"compacted": false, "reason": "no older interaction"})
}

// stopCompaction cancels a compaction when the server ends. The commit keeps the
// usage of the billed attempts.
func (s *Server) stopCompaction() {
	current := s.compaction
	if current == nil {
		return
	}
	current.cancel()
	if current.report == nil {
		if current.events != nil {
			for range current.events {
			}
		}
		report := <-current.done
		current.report = &report
	}
	s.compaction, s.compacting = nil, false
	_, _ = s.app.CommitCompaction(*current.report)
}

// handleDuringCompaction refuses session changes and unknown writes, and defers
// the changes that would alter the request the summary is validated against.
func (s *Server) handleDuringCompaction(id string, command protocol.Command) (bool, error) {
	queueWith := func(reply map[string]any, write func() error) (bool, error) {
		if err := s.deferWrite(write); err != nil {
			return true, err
		}
		if reply == nil {
			reply = map[string]any{}
		}
		reply["queued"], reply["deferred"], reply["message"] = true, true, queuedForCompaction
		return true, s.sendResult(id, reply)
	}
	queue := func(write func() error) (bool, error) { return queueWith(nil, write) }
	queueGoal := func(reply map[string]any) (bool, error) {
		if s.isReadOnly() {
			return true, errors.New("read-only host inspection does not allow goal writes")
		}
		return queueWith(reply, func() error { _, err := s.handleGoal(command); return err })
	}
	switch c := command.(type) {
	case protocol.SetSandboxCommand:
		if c.Backend == nil && !c.Reset {
			return false, nil
		}
	case protocol.SetModeCommand:
		mode, ok := policy.ParseMode(c.Mode)
		if !ok {
			return true, errors.New("invalid tool mode")
		}
		if mode == policy.ModeExec && s.isReadOnly() {
			return true, errors.New("read-only host inspection does not permit EXEC mode")
		}
		return queue(func() error { return s.app.SetMode(c.Mode) })
	case protocol.SetApprovalPolicyCommand:
		if c.Mode == nil {
			return false, nil
		}
		if _, ok := policy.ParseApprovalMode(*c.Mode); !ok {
			return true, errors.New("invalid approval policy mode")
		}
		mode := *c.Mode
		return queue(func() error { return s.app.SetApprovalPolicy(&mode) })
	case protocol.SetDelegationCommand:
		if s.isReadOnly() {
			return true, errors.New("read-only host inspection does not permit delegation")
		}
		target := s.delegationTarget(c.Enabled)
		if maximum := s.app.Config().MaxSubagents; target && (maximum < 1 || maximum > 8) {
			return true, errors.New("max_subagents must be 1 through 8 for delegation")
		}
		handled, err := queue(func() error { return s.app.SetDelegation(target) })
		if err == nil {
			s.pendingDelegation = &target
		}
		return handled, err
	case protocol.SetFallbackCommand:
		if c.Route != nil {
			if _, err := harness.ParseRoleRoute(*c.Route); err != nil {
				return true, err
			}
		}
		return queue(func() error { return s.app.SetFallback(c.Route) })
	case protocol.SetAdhdCommand:
		return queue(func() error { return s.app.SetADHD(c.Enabled) })
	case protocol.SetThinkingCommand:
		if s.isReadOnly() {
			return true, errReadOnlyWrite
		}
		return queue(func() error { return s.app.SetThinking(c.Effort) })
	case protocol.SetYoloCommand:
		current, _ := s.snapshot["yolo"].(bool)
		target := !current
		if c.On != nil {
			target = *c.On
		}
		if target && s.isReadOnly() {
			return true, errors.New("read-only host inspection does not permit YOLO mode")
		}
		return queue(func() error { return s.app.SetYolo(&target) })
	case protocol.SelectModelCommand:
		if s.isReadOnly() {
			return true, errReadOnlyWrite
		}
		return queue(func() error { return s.app.SelectModel(c.Provider, c.Model) })
	case protocol.SelectAccountCommand:
		if s.isReadOnly() {
			return true, errReadOnlyWrite
		}
		state := s.stateDir()
		return queue(func() error { return harness.SelectAccount(state, c.Provider, c.AccountID) })
	case protocol.ApplySettingsCommand:
		return s.handleDuringTurn(id, command)
	case protocol.SetFavoriteCommand:
		if c.Session != s.sessionID() {
			return true, errors.New("stale favorite session identity")
		}
		reply := map[string]any{"session_id": c.Session, "prompt_id": c.PromptID, "favorite": c.Favorite}
		return queueWith(reply, func() error {
			_, err := s.app.SetFavorite(c.FavoriteUpdate)
			return err
		})
	case protocol.UpdateTasksCommand:
		tasks := s.app.Tasks()
		if tasks == nil {
			return true, errors.New("task tracking is not enabled")
		}
		return queue(func() error {
			_, err := tasks.Update(c.TaskUpdate)
			return err
		})
	case protocol.GoalSetCommand:
		return queueGoal(map[string]any{"objective": c.Objective})
	case protocol.GoalClearCommand:
		return queueGoal(map[string]any{"cleared": true})
	case protocol.GoalPauseCommand, protocol.GoalResumeCommand, protocol.GoalSaveCommand,
		protocol.GoalSelectCommand, protocol.GoalUpdateCommand, protocol.GoalDeleteCommand:
		return queueGoal(nil)
	}
	switch command.Method() {
	case "compact":
		return true, errors.New("compaction is in progress")
	case "new_session", "resume", "branch_session", "rewind_session", "delete_session", "restore_session", "set_sandbox":
		return true, errors.New("compaction is in progress; finish or cancel it before changing sessions")
	case "cancel", "login_cancel", "state", "shutdown", "goal_status", "goal_list",
		"permission_list", "approval_profile", "prompt", "btw", "request", "exec", "steer", "approve_tool",
		"answer_question", "read_interaction", "read_favorite", "read_tasks",
		"get_settings", "usage", "stats", "jobs", "list_jobs", "list_agents", "agent_detail", "job_output",
		"list_sessions", "list_session_trash", "session_tree", "list_models", "list_accounts", "api_proxy":
		return false, nil
	}
	return true, errCompacting
}
