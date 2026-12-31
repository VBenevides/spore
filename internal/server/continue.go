// Turns that the server starts by itself, and the other work after a turn.

package server

import (
	"context"
	"encoding/json/v2"
	"maps"
	"reflect"
	"slices"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	promptWithdrawWindow = 5 * time.Second
	recoveryPrompt       = "Continue the interrupted work"
	idleGoalDelay        = 500 * time.Millisecond
)

// agentState is the last delegated-agent listing that was read.
type agentState struct {
	session string
	stamp   harness.DelegationStamp
	seen    bool
}

// continuation is the state that decides what follows a turn.
type continuation struct {
	started      time.Time
	withdrawable bool // only a composer prompt can be withdrawn
	withdraw     bool
	turnAccount  string // the account that started the running turn
	account      string // the account of the last composer prompt
	continued    []string
}

// routeChanged reports a turn that ended on another route or account.
func routeChanged(previous, snapshot map[string]any) bool {
	return slices.ContainsFunc([]string{"provider", "model", "route_role", "account"}, func(key string) bool {
		return !reflect.DeepEqual(previous[key], snapshot[key])
	})
}

func outputTokens(snapshot map[string]any) uint64 {
	usage, _ := snapshot["usage"].(map[string]uint64)
	return usage["output_tokens"]
}

// afterTurn starts the turn that follows a finished one, if any.
func (s *Server) afterTurn(ctx context.Context, done promptDone, previous map[string]any, events *chan agent.Event, finished *chan promptDone) error {
	if err := s.finishCompactionIfReady(); err != nil {
		return err
	}
	config := s.app.Config()
	account := s.app.ActiveAccountID()
	if harness.IsQuotaEnding(done.err) && config.AutoContinueOnQuota && !config.ReadOnlyHost &&
		s.next.account != "" && account != "" && account != s.next.account && !slices.Contains(s.next.continued, account) {
		// The account joins the list first, so a return to it ends the chain.
		s.next.continued = append(s.next.continued, account)
		s.next.account = account
		// A marker in the failed turn settles the goal, and leaves nothing to retry.
		if notice := harness.ReportedGoal(s.stateDir(), s.sessionID(), done.text); notice != "" {
			return s.emitCore(nil, protocol.NoticeEvent{Message: notice})
		}
		notice := "Quota exhausted; switched accounts and continuing automatically. Set auto_continue_on_quota to false to stop this."
		if err := s.emitCore(nil, protocol.NoticeEvent{Message: notice}); err != nil {
			return err
		}
		return s.startOwnTurn(ctx, recoveryPrompt, events, finished)
	}
	status := "completed"
	text := done.text
	if done.err != nil {
		text = ""
		if status = "failed"; done.cancelled {
			status = "cancelled"
		}
	}
	tokens := outputTokens(s.snapshot) - min(outputTokens(s.snapshot), outputTokens(previous))
	step := harness.FollowGoal(s.stateDir(), s.sessionID(), text, status, tokens)
	if step.Notice != "" {
		return s.emitCore(nil, protocol.NoticeEvent{Message: step.Notice})
	}
	if step.Prompt != "" && len(s.restartKeys) == 0 {
		return s.startOwnTurn(ctx, step.Prompt, events, finished)
	}
	return nil
}

// finishTurnState withdraws a prompt that was cancelled before it had an effect.
func (s *Server) finishTurnState(done promptDone) (bool, error) {
	if !s.next.withdraw || done.err == nil || !done.cancelled {
		return false, nil
	}
	id, err := s.app.WithdrawLastPrompt()
	if err != nil {
		return false, s.emitCore(nil, protocol.ErrorEvent{Message: "The cancelled prompt was not withdrawn: " + err.Error()})
	}
	if id == 0 {
		return false, nil
	}
	turn := s.turnID
	return true, s.emitCore(&turn, protocol.PromptWithdrawnEvent{PromptID: id})
}

// stopJobs cancels running jobs. A process can ignore SIGTERM for seconds, so
// only the cancellation itself happens in the loop.
func (s *Server) stopJobs() error {
	jobs := s.app.Jobs()
	if jobs == nil {
		return nil
	}
	session := jobs.Session()
	report := func(err error) error {
		return s.emitCore(nil, protocol.JobStorageErrorEvent{SessionID: session, Message: err.Error()})
	}
	wait, err := jobs.StopRunning()
	if err != nil {
		return report(err)
	}
	s.lookups.Add(1)
	go func() {
		defer s.lookups.Done()
		if err := wait(); err != nil {
			_ = report(err) // a stalled consumer is detected by the request loop
		}
	}()
	return nil
}

// resumeGoal re-arms the goal and takes its next turn, or a resumed goal would
// sit still until the next prompt.
func (s *Server) resumeGoal(ctx context.Context, id string, command protocol.GoalResumeCommand, events *chan agent.Event, finished *chan promptDone) error {
	goal, err := s.handleGoal(command)
	if err != nil {
		return err
	}
	if err := s.sendResult(id, goal); err != nil {
		return err
	}
	if s.running || s.compaction != nil {
		return s.emitCore(nil, protocol.NoticeEvent{Message: "Goal resumed; the next finished turn continues it."})
	}
	return s.startOwnTurn(ctx, "Continue your goal", events, finished)
}

// refreshReasoningLevels resends the state when a model list request changed the
// offered levels.
func (s *Server) refreshReasoningLevels() error {
	if !s.initial || s.running {
		return nil
	}
	levels := s.app.ReasoningLevels()
	if known, _ := s.snapshot["reasoning_efforts"].([]string); slices.Equal(known, levels) {
		return nil
	}
	return s.patchSnapshot("reasoning_efforts", levels)
}

// startOwnTurn runs a prompt that no request asked for.
func (s *Server) startOwnTurn(ctx context.Context, prompt string, events *chan agent.Event, finished *chan promptDone) error {
	err := s.startTurn(ctx, "", false, events, finished, func(run context.Context, ch chan agent.Event) (string, error) {
		return s.app.RunPrompt(run, prompt, ch)
	})
	if err != nil {
		// The idle fallback would try the same turn again without end.
		if goals, goalErr := s.goals(); goalErr == nil {
			_, _ = goals.Pause()
		}
		return s.emitCore(nil, protocol.ErrorEvent{Message: err.Error()})
	}
	return nil
}

// idleGoal fires when an active goal waits for its next turn.
func (s *Server) idleGoal() <-chan time.Time {
	if !s.initial || s.isReadOnly() || s.running || s.compaction != nil || s.loginActive() ||
		harness.IdleGoalPrompt(s.stateDir(), s.sessionID()) == "" {
		return nil
	}
	return time.After(idleGoalDelay)
}

func (s *Server) continueIdleGoal(ctx context.Context, events *chan agent.Event, finished *chan promptDone) error {
	prompt := harness.IdleGoalPrompt(s.stateDir(), s.sessionID())
	if prompt == "" {
		return nil
	}
	if err := s.startOwnTurn(ctx, prompt, events, finished); err != nil || !s.running {
		return err
	}
	return s.emitCore(nil, protocol.NoticeEvent{Message: "Goal continued automatically. /goal pause stops it."})
}

// agentPoll ticks while delegation can change the agent list. Sub-agents run
// outside the turn, so no event reports them.
func (s *Server) agentPoll(ticker *time.Ticker) <-chan time.Time {
	delegation, _ := s.snapshot["delegation"].(map[string]any)
	if enabled, _ := delegation["enabled"].(bool); !s.initial || !enabled {
		return nil
	}
	return ticker.C
}

func agentKeys(agents []any) []string {
	keys := make([]string, 0, len(agents))
	for _, entry := range agents {
		var agent struct {
			ID     string `json:"id"`
			Status string `json:"status"`
		}
		if data, err := protocol.Encode(entry); err == nil && json.Unmarshal(data, &agent) == nil {
			keys = append(keys, agent.ID+":"+agent.Status)
		}
	}
	slices.Sort(keys)
	return keys
}

// pollAgents resends the state when the agent list changed.
func (s *Server) pollAgents() error {
	session := s.sessionID()
	stamp, err := harness.DelegationListStamp(s.stateDir(), &session)
	if err != nil {
		return nil
	}
	if s.agents.seen && s.agents.session == session && s.agents.stamp.Equal(stamp) {
		return nil
	}
	listed, err := harness.ListDelegation(s.stateDir(), &session)
	if err != nil {
		return nil
	}
	s.agents = agentState{session, stamp, true}
	agents := []any{}
	for _, agent := range listed {
		agents = append(agents, map[string]any{
			"id": agent.ID, "task": agent.Task, "status": agent.Status,
			"started": agent.StartedAt, "output": agent.Output, "error": agent.Error,
		})
	}
	delegation, _ := s.snapshot["delegation"].(map[string]any)
	known, _ := delegation["agents"].([]any)
	if slices.Equal(agentKeys(agents), agentKeys(known)) {
		return nil
	}
	delegation = maps.Clone(delegation)
	delegation["agents"] = agents
	return s.patchSnapshot("delegation", delegation)
}
