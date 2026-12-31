// Context changes of a turn: durable checkpoints, recovery from a context
// limit, and the summary jobs.

package agent

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"slices"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	compactingNotice    = "Model context limit reached; compacting older conversation."
	continuedNotice     = "Context compacted; continuing the interrupted work."
	midTurnNotice       = "Compaction threshold reached; compacting before the work continues."
	midTurnFailedNotice = "Context compaction failed; continuing with the current context."
	settleFailedNotice  = "Context compaction failed; the interaction finished with the current context."
)

// commitContext saves a context change once and reports it.
func (a *Agent) commitContext(ctx context.Context, request models.Request, turn *Turn, events chan<- Event) error {
	if sameMessages(request.Messages, turn.History) {
		return nil
	}
	if ctx.Err() != nil {
		return cancelledError(ctx)
	}
	checkpoint, err := CheckpointTransition(turn.Store.Records(), turn.History, request.Messages)
	if err != nil || checkpoint == nil {
		return err
	}
	tokens := uint64(request.EstimatedTokens())
	if err := record(turn.Store, map[string]any{
		"type": "context_checkpoint", "through": checkpoint.Through, "active_from": checkpoint.ActiveFrom,
		"summary": checkpoint.Summary, "preserved_users": nullable(checkpoint.PreservedUsers), "context_tokens": tokens,
	}); err != nil {
		return err
	}
	turn.History = slices.Clone(request.Messages)
	if err := emit(events, ContextCommittedEvent{
		Through: checkpoint.Through, ActiveFrom: checkpoint.ActiveFrom,
		Summary: checkpoint.Summary, PreservedUsers: checkpoint.PreservedUsers,
	}); err != nil {
		return err
	}
	return emit(events, protocol.ContextSizeEvent{Tokens: tokens})
}

// nullable writes a missing list as null.
func nullable(messages []models.Message) any {
	if messages == nil {
		return nil
	}
	return messages
}

func (a *Agent) recordSummaryUsage(turn *Turn, events chan<- Event, usage []models.Usage) error {
	for _, used := range usage {
		if err := record(turn.Store, map[string]any{"type": "usage", "source": "compaction", "usage": used}); err != nil {
			return err
		}
		if err := emit(events, usageEvent(used)); err != nil {
			return err
		}
	}
	return nil
}

func (a *Agent) discardPending(pending **BackgroundCompaction, turn *Turn, events chan<- Event) error {
	job := *pending
	if job == nil {
		return nil
	}
	*pending = nil
	job.Cancel()
	return a.recordSummaryUsage(turn, events, job.Wait().Usage)
}

// prepareRequest runs the compaction that must finish before the request.
func (a *Agent) prepareRequest(ctx context.Context, request models.Request, turn *Turn, events chan<- Event) (models.Request, error) {
	if a.context == nil {
		return request, nil
	}
	prepared, usage, err := a.context.Prepare(ctx, request, turn.Store.Records(), events)
	if failure := a.recordSummaryUsage(turn, events, usage); failure != nil {
		return prepared, failure
	}
	return prepared, err
}

// recoverContext compacts once after a context-limit rejection and returns the
// request to retry. A failure is final.
func (a *Agent) recoverContext(ctx context.Context, prepared models.Request, turn *Turn, events chan<- Event) (models.Request, error) {
	var none models.Request
	if ctx.Err() != nil {
		return none, cancelledError(ctx)
	}
	if a.context == nil {
		return none, ErrContextLimit
	}
	recovered, usage, err := a.context.Recover(ctx, prepared, turn.Store.Records(), events)
	if failure := a.recordSummaryUsage(turn, events, usage); failure != nil {
		return none, failure
	}
	switch {
	case ctx.Err() != nil || errors.Is(err, models.ErrCancelled):
		return none, cancelledError(ctx)
	case isContextLimit(err):
		return none, &ContextRecoveryError{"summary input still exceeds the model context limit after bounded recovery"}
	case err != nil:
		return none, &ContextRecoveryError{"forced summary could not be produced"}
	case recovered == nil:
		return none, &ContextRecoveryError{"no older interaction remains to compact"}
	}
	if err := a.commitContext(ctx, *recovered, turn, events); err != nil {
		return none, err
	}
	request, err := a.context.ModelView(*recovered)
	if err != nil {
		return none, err
	}
	if request.CheckBudget(a.provider.Model()) != nil {
		return none, &ContextRecoveryError{"compacted request failed validation"}
	}
	return request, nil
}

func (a *Agent) modelView(request models.Request) (models.Request, error) {
	if a.context == nil {
		return request, nil
	}
	return a.context.ModelView(request)
}

func (a *Agent) parallelCompaction() bool {
	return a.context != nil && a.context.ParallelCompaction() && !a.context.CompactionRequestedNow()
}

func (a *Agent) compactionRequestedNow() bool {
	return a.context != nil && a.context.CompactionRequestedNow()
}

func (a *Agent) compactionPolicy() (CompactionPolicy, bool) {
	if a.context == nil {
		return CompactionPolicy{}, false
	}
	return a.context.CompactionPolicy()
}

// finishInteraction compacts at the end of a turn. A failed summary never fails
// a completed turn.
func (a *Agent) finishInteraction(ctx context.Context, turn *Turn, tools toolSet, toolPolicy policy.ToolPolicy, events chan<- Event) error {
	if a.context == nil {
		return nil
	}
	defer protocol.Trace(protocol.TraceContext)()
	request := a.interactionRequest(turn.System, turn.History, tools, toolPolicy)
	settled, usage, err := a.context.Prepare(ctx, request, turn.Store.Records(), events)
	if failure := a.recordSummaryUsage(turn, events, usage); failure != nil {
		return failure
	}
	if ctx.Err() != nil {
		return nil
	}
	if err != nil {
		return notice(events, settleFailedNotice)
	}
	return a.commitContext(ctx, settled, turn, events)
}

// startAutoCompaction summarizes the messages before the current interaction
// while the turn runs.
func (a *Agent) startAutoCompaction(ctx context.Context, turn *Turn, events chan<- Event, tools toolSet, toolPolicy policy.ToolPolicy, start int, pending **BackgroundCompaction) {
	if *pending != nil || !a.parallelCompaction() {
		return
	}
	request := a.interactionRequest(turn.System, turn.History, tools, toolPolicy)
	*pending = a.context.StartBackgroundCompaction(ctx, request, turn.Store.Records(), start, events)
}

// awaitPending takes the result of the summary job. It returns nil when there
// is nothing to apply.
func (a *Agent) awaitPending(ctx context.Context, turn *Turn, events chan<- Event, pending **BackgroundCompaction) (*PreparedCompaction, error) {
	job := *pending
	if job == nil {
		return nil, nil
	}
	*pending = nil
	outcome := job.Wait()
	if err := a.recordSummaryUsage(turn, events, outcome.Usage); err != nil {
		return nil, err
	}
	switch {
	case ctx.Err() != nil:
		return nil, nil
	case outcome.Err != nil:
		return nil, notice(events, settleFailedNotice)
	}
	return outcome.Prepared, nil
}

func (a *Agent) finishBackground(ctx context.Context, turn *Turn, tools toolSet, toolPolicy policy.ToolPolicy, events chan<- Event, start int, pending **BackgroundCompaction) error {
	if a.context == nil {
		return nil
	}
	a.startAutoCompaction(ctx, turn, events, tools, toolPolicy, start, pending)
	prepared, err := a.awaitPending(ctx, turn, events, pending)
	if err != nil || prepared == nil {
		return err
	}
	if !a.context.BackgroundCompactionIsDurable() {
		if a.context.CommitEphemeralCompaction(*prepared, turn.History, start) != nil {
			return notice(events, settleFailedNotice)
		}
		return nil
	}
	messages := append(append([]models.Message{}, prepared.Prefix...), turn.History[start:]...)
	request := a.interactionRequest(turn.System, messages, tools, toolPolicy)
	if a.context.ValidateCompactedRequest(request) != nil {
		return notice(events, settleFailedNotice)
	}
	if err := a.commitContext(ctx, request, turn, events); err != nil {
		return err
	}
	a.context.CommitCompactionSummary(prepared.Summary)
	return nil
}

// slimView is the view of a slim context that compacts inside a turn.
type slimView struct {
	view     *[]models.Message
	identity jsontext.Value
}

// compactMidTurn compacts a long turn that crossed the trigger, so that the
// provider does not reject it, and asks the model to continue. A failed summary
// clears enabled, so that it is not tried after every result.
func (a *Agent) compactMidTurn(ctx context.Context, slim *slimView, enabled *bool, pending **BackgroundCompaction, turn *Turn, tools toolSet, toolPolicy policy.ToolPolicy, events chan<- Event) (bool, error) {
	// Only a final tool result shows that the model is in the middle of work.
	if !*enabled || len(turn.History) == 0 || turn.History[len(turn.History)-1].Role != "tool" {
		return false, nil
	}
	history := turn.History
	if slim != nil {
		history = *slim.view
	}
	request := a.interactionRequest(turn.System, history, tools, toolPolicy)
	over := false
	if slim != nil {
		over = a.slimCompactionNeeded(request)
	} else if trigger, ok := a.compactionPolicy(); ok {
		view, err := a.context.ModelView(request)
		if err != nil {
			return false, err
		}
		over = trigger.ShouldCompact(view)
	}
	if !over {
		return false, nil
	}
	if err := a.discardPending(pending, turn, events); err != nil {
		return false, err
	}
	if err := notice(events, midTurnNotice); err != nil {
		return false, err
	}
	var compacted bool
	var err error
	if slim != nil {
		compacted, err = a.compactSlimView(ctx, slim.view, turn, events, slim.identity)
	} else {
		compacted, err = a.compactHistory(ctx, request, turn, events)
	}
	if err != nil {
		// The request can still fit, so continue. A real rejection uses the
		// usual recovery.
		if _, ok := modelError(err); ok && ctx.Err() == nil {
			*enabled = false
			return false, notice(events, midTurnFailedNotice)
		}
		return false, err
	}
	if !compacted {
		return false, nil
	}
	continuation := models.UserMessage(CompactionContinuationPrompt)
	if err := appendValue(turn.Store, ContinuationRecord(CompactionContinuationPrompt)); err != nil {
		return false, err
	}
	turn.History = append(turn.History, continuation)
	if slim != nil {
		*slim.view = append(*slim.view, continuation)
	}
	return true, nil
}

// compactHistory compacts the history of the regular loop. It compares what the
// model would receive.
func (a *Agent) compactHistory(ctx context.Context, request models.Request, turn *Turn, events chan<- Event) (bool, error) {
	if a.context == nil {
		return false, nil
	}
	before, err := a.context.ModelView(request)
	if err != nil {
		return false, err
	}
	prepared, err := a.prepareRequest(ctx, request, turn, events)
	if err != nil {
		return false, err
	}
	if err := a.commitContext(ctx, prepared, turn, events); err != nil {
		return false, err
	}
	after, err := a.context.ModelView(prepared)
	if err != nil {
		return false, err
	}
	return !sameMessages(after.Messages, before.Messages), nil
}
