// What a finished turn leaves behind: quota retries, a cancelled prompt to
// withdraw, and the active goal.

package harness

import (
	"fmt"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
)

// IsQuotaEnding reports a turn that ended because quota ran out.
func IsQuotaEnding(err error) bool { return quotaEnded(err) }

// ActiveAccountID is the account that serves the current route, or "".
func (a *Application) ActiveAccountID() string {
	a.mu.RLock()
	defer a.mu.RUnlock()
	kind := models.Codex
	if a.config.Provider != nil {
		kind = *a.config.Provider
	}
	if snapshot, err := CredentialStore(a.config.StateDir).Snapshot(); err == nil {
		if account, ok := snapshot.Active(kind.CredentialID(), models.Now()); ok {
			return account.ID
		}
	}
	return ""
}

// ReasoningLevels lists the levels that the current model offers.
func (a *Application) ReasoningLevels() []string {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.reasoningLevels()
}

// WithdrawLastPrompt removes the page of a prompt that had no model or tool
// effect. It returns zero when the prompt stays.
func (a *Application) WithdrawLastPrompt() (uint64, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if len(a.history) == 0 || a.history[len(a.history)-1].Role != "user" {
		return 0, nil
	}
	records := a.session.Records()
	for index := len(records) - 1; index >= 0; index-- {
		if detached, ok := IsPageStart(records[index]); !ok || detached {
			continue
		}
		id := uint64(index + 1)
		if !CanWithdrawPrompt(records, id, len(records)) {
			return 0, nil
		}
		if err := a.session.Append(mustJSON(map[string]any{"type": "prompt_withdrawn", "prompt_id": id})); err != nil {
			return 0, err
		}
		history, err := a.session.History()
		if err != nil {
			return 0, err
		}
		a.replaceHistoryLocked(history)
		return id, nil
	}
	return 0, nil
}

// GoalStep is what one finished turn means for the active goal. Prompt starts
// the next goal turn, Notice tells the user how the goal ended.
type GoalStep struct {
	Notice string
	Prompt string
}

// IdleGoalPrompt hands an active goal back for its next turn, or returns "".
func IdleGoalPrompt(stateDir, session string) string {
	goals, err := SessionGoals(stateDir, session)
	if err != nil {
		return ""
	}
	if goal, err := goals.Load(); err == nil && goal != nil && goal.Status == GoalActive {
		return continuationPrompt(goal.Objective)
	}
	return ""
}

// FollowGoal counts a finished turn towards the active goal.
func FollowGoal(stateDir, session, text, status string, tokens uint64) GoalStep {
	goals, err := SessionGoals(stateDir, session)
	if err != nil {
		return GoalStep{Notice: "Goal not advanced: session identity is invalid"}
	}
	step, err := advanceGoal(goals, text, status, tokens)
	if err != nil {
		// An active goal would be restarted and fail the same way again.
		_, _ = goals.Pause()
		return GoalStep{Notice: "Goal not advanced and paused: " + err.Error()}
	}
	return step
}

func advanceGoal(goals Goals, text, status string, tokens uint64) (GoalStep, error) {
	var none GoalStep
	goal, err := goals.Load()
	if err != nil || goal == nil || goal.Status != GoalActive {
		return none, err
	}
	line := terminalControlLine(text)
	record := func() (*GoalStep, error) {
		accounted, err := goals.RecordTurn(tokens)
		if err != nil {
			return nil, err
		}
		*goal = accounted
		if accounted.Status != GoalStopped {
			return nil, nil
		}
		reason := "goal budget exhausted"
		if accounted.StopReason != nil {
			reason = *accounted.StopReason
		}
		return &GoalStep{Notice: "Goal stopped: " + reason}, nil
	}
	if reason, ok := strings.CutPrefix(line, "GOAL_PAUSED:"); ok && strings.TrimSpace(reason) != "" {
		if stopped, err := record(); err != nil || stopped != nil {
			return orNone(stopped), err
		}
		_, err := goals.Pause()
		return GoalStep{Notice: fmt.Sprintf("Goal paused after a user-requested pause: %s turn; /goal resume continues it.",
			clipBytes(strings.TrimSpace(reason), 200))}, err
	}
	argument, complete := strings.CutPrefix(line, "GOAL_COMPLETE:")
	blocked := false
	if !complete {
		argument, blocked = strings.CutPrefix(line, "GOAL_BLOCKED:")
	}
	if argument = strings.TrimSpace(argument); argument != "" && complete {
		output := clipBytes(argument, GoalMaxOutputBytes)
		_, err := goals.Complete([]string{output})
		return GoalStep{Notice: "Goal complete: " + output}, err
	}
	if argument != "" && blocked {
		// A stop reason has 200 bytes. A longer one must not leave the goal
		// active.
		reason := clipBytes(argument, 200)
		_, err := goals.Stop(reason)
		return GoalStep{Notice: "Goal blocked: " + reason}, err
	}
	// A failed or cancelled turn says nothing about the goal, and a retry would
	// loop on the same failure.
	if status != "completed" {
		_, err := goals.Pause()
		return GoalStep{Notice: fmt.Sprintf("Goal paused after a %s turn; /goal resume continues it.", status)}, err
	}
	if stopped, err := record(); err != nil || stopped != nil {
		return orNone(stopped), err
	}
	return GoalStep{Prompt: continuationPrompt(goal.Objective)}, nil
}

func orNone(step *GoalStep) GoalStep {
	if step == nil {
		return GoalStep{}
	}
	return *step
}

// terminalControlLine is the last line outside code fences, so a quoted marker
// does not count.
func terminalControlLine(text string) string {
	fence, length, terminal := byte(0), 0, ""
	for _, line := range strings.Split(text, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		first := line[0]
		count := len(line) - len(strings.TrimLeft(line, string(first)))
		switch {
		case fence != 0:
			if first == fence && count >= length && strings.TrimSpace(line[count:]) == "" {
				fence = 0
			}
			terminal = ""
		case (first == '`' || first == '~') && count >= 3:
			fence, length, terminal = first, count, ""
		default:
			terminal = line
		}
	}
	return terminal
}

// clipBytes is the longest prefix within limit bytes that ends on a rune.
func clipBytes(text string, limit int) string {
	end := min(len(text), limit)
	for end < len(text) && !utf8.RuneStart(text[end]) {
		end--
	}
	return strings.TrimRight(text[:end], " \t\r\n")
}

func continuationPrompt(objective string) string {
	return "Continue following the goal.\n\nObjective: " +
		objective +
		"\n\nThe objective is not complete. Do not stop to ask for confirmation, and do not end the turn because one step finished. Pick up the next unfinished step, verify it, keep the tree clean, and continue working.\n\nContext-window pressure, a large scope, and unfinished coverage are not blockers. Save progress, evidence, and the next step in a durable checkpoint. The host compacts context automatically and continues active goals across turns. No model-callable compaction tool is required. Resume from the checkpoint after compaction. Do not confuse the context window with the cumulative goal token budget. Preserve goal budgets and security controls. Report an actual compaction failure with its observed error, not a predicted lack of context. A blocked subtask does not block independent work. Record its blocker and continue other authorized steps. Emit GOAL_BLOCKED only when no further authorized progress is possible.\n\nIf the user asks to stop, pause, or finish this iteration and then stop, honor the request. Answer the message and save a checkpoint. End with `GOAL_PAUSED: <reason>` on the final line. Do not pause for quoted examples or requests to continue.\n\nWhen the goal is complete or genuinely blocked, end with one marker line of its own:\n\n- `GOAL_COMPLETE: <durable result>` - the objective is met. Put the concrete output in the argument: what changed, which checks passed, which commit.\n- `GOAL_BLOCKED: <reason>` - only for a real blocker: missing access, approval, credentials, hardware, or a decision only the user can make. Say what is needed to unblock it.\n\nIf work remains and nothing blocks it, emit neither marker. The goal controller starts the next turn automatically, counts it against the token budget, and keeps going until the objective is complete, the budget runs out, or you report a blocker."
}

// ReportedGoal settles the goal only when a turn reports an outcome, because a
// retried turn runs the work again. It returns "" when nothing was settled.
func ReportedGoal(stateDir, session, text string) string {
	line := terminalControlLine(text)
	argument, ok := strings.CutPrefix(line, "GOAL_COMPLETE:")
	if !ok {
		argument, ok = strings.CutPrefix(line, "GOAL_BLOCKED:")
	}
	if !ok || strings.TrimSpace(argument) == "" {
		return ""
	}
	goals, err := SessionGoals(stateDir, session)
	if err != nil {
		return ""
	}
	step, err := advanceGoal(goals, line, "completed", 0)
	if err != nil {
		return "Goal not advanced: " + err.Error()
	}
	return step.Notice
}
