// The regular agent loop.

package agent

import (
	"context"
	"fmt"
	"slices"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	// One temporary reminder after the affected checks pass. It goes only in
	// the request, never in the history or the journal.
	completionReminderAfter = 8
	completionReminder      = "Host reminder: the directly affected checks have passed. Stop when the requested behavior is implemented. Report optional tests, changelogs, adjacent callbacks, or speculative verification as follow-ups instead of implementing them. Do not reopen settled decisions without new evidence."
)

type regularLoop struct {
	tools         toolSet
	start         int // of the interaction in the history
	seen          map[string]bool
	early         *earlyStarts
	verification  *verificationTracker
	continuations int
	requests      int
	reminderSent  bool
	recovered     bool
	background    bool
	midTurn       bool
	// A compaction inside the turn rewrites the history, so start no longer
	// marks the split of a summary job.
	compactedMidTurn bool
}

func seenCalls(history []models.Message) map[string]bool {
	seen := map[string]bool{}
	for _, message := range history {
		for _, call := range message.ToolCalls {
			seen[call.ID] = true
		}
	}
	return seen
}

func (a *Agent) signatures(turn *Turn, tools toolSet, toolPolicy policy.ToolPolicy) (input, configuration, environment string) {
	data := fmt.Sprintf("%s\x00%v\x00%v", turn.System, toolPolicy.Mode(), toolPolicy.PermissionMode())
	for _, value := range []*string{a.profile, a.agentBackend} {
		if value != nil {
			data += *value
		}
		data += "\x00"
	}
	for _, name := range tools.names() {
		data += fmt.Sprintf("\x00%s\x00%t%t%t", name, toolPolicy.Enabled(name), exposed(tools[name]), tools[name].ReadOnly())
	}
	return inputSignature(turn.History), digest([]byte(data)), environmentSignature(a.environment, a.provider.Model())
}

func (a *Agent) runRegular(ctx context.Context, turn *Turn, events chan<- Event, promptID uint64, pending **BackgroundCompaction) (string, error) {
	setup := protocol.Trace(protocol.TraceTurnSetup)
	tools := a.tools()
	input, configuration, environment := a.signatures(turn, tools, a.Policy())
	loop := &regularLoop{
		tools: tools, start: len(turn.History) - 1, seen: seenCalls(turn.History),
		verification: newVerificationTracker([stateDimensions]string{
			"initial-source", input, "initial-dependency", configuration, environment,
		}),
		background: true, midTurn: true,
	}
	setup()
	// Calls that started early and did not reach their group stop here.
	defer func() { loop.early.close() }()
	for {
		if ctx.Err() != nil {
			return "", cancelledError(ctx)
		}
		// Count the request, and compact inside the turn from the second one.
		loop.requests++
		if loop.requests > 1 {
			compacted, err := a.compactMidTurn(ctx, nil, &loop.midTurn, pending, turn, loop.tools, a.Policy(), events)
			if err != nil {
				return "", err
			}
			loop.compactedMidTurn = loop.compactedMidTurn || compacted
		}
		if err := a.emitSteering(promptID, turn, events); err != nil {
			return "", err
		}
		toolPolicy := a.Policy()
		built := protocol.Trace(protocol.TraceRequestBuild)
		request, view, err := a.regularRequest(ctx, loop, turn, events, toolPolicy, pending)
		built()
		if err != nil {
			return "", err
		}
		out, err := a.completeWithRecovery(ctx, loop, request, view, turn, events, pending)
		if err != nil {
			return "", err
		}
		loop.early.close()
		loop.early = out.early
		// A recovered request turns the parallel compaction off for the loop.
		loop.background = loop.background && !loop.recovered
		reply := out.reply
		assistant := models.AssistantMessage(reply, a.reasoningTrace.Load())
		if err := record(turn.Store, map[string]any{"type": "message", "message": assistant}); err != nil {
			return "", err
		}
		turn.History = append(turn.History, assistant)
		if reply.Truncated {
			// A marker without provider text.
			if err := record(turn.Store, map[string]any{
				"type": "truncated", "continuations": loop.continuations,
				"exhausted": out.exhausted, "stop_reason": reply.StopReason,
			}); err != nil {
				return "", err
			}
		}
		parallel := loop.background && a.parallelCompaction()
		if !parallel {
			if err := a.discardPending(pending, turn, events); err != nil {
				return "", err
			}
		}
		parallel = parallel && !loop.compactedMidTurn
		if parallel {
			a.startAutoCompaction(ctx, turn, events, loop.tools, toolPolicy, loop.start, pending)
		}
		if len(reply.ToolCalls) == 0 {
			if a.steering.pending() && !reply.Truncated {
				continue
			}
			if out.exhausted || reply.Truncated {
				return "", ErrIncompleteResponse
			}
			if parallel {
				err = a.finishBackground(ctx, turn, loop.tools, toolPolicy, events, loop.start, pending)
			} else {
				err = a.finishInteraction(ctx, turn, loop.tools, toolPolicy, events)
			}
			if err != nil {
				return "", err
			}
			return reply.Text, nil
		}
		if reply.Truncated {
			if err := rejectTruncatedCalls(reply.ToolCalls, turn, events); err != nil {
				return "", err
			}
			continue
		}
		if err := a.runCalls(ctx, loop, reply.ToolCalls, turn, events); err != nil {
			return "", err
		}
	}
}

// regularRequest builds the request and the view of it that the model gets.
func (a *Agent) regularRequest(ctx context.Context, loop *regularLoop, turn *Turn, events chan<- Event, toolPolicy policy.ToolPolicy, pending **BackgroundCompaction) (request, view models.Request, err error) {
	info := a.provider.Model()
	parallel := loop.background && a.parallelCompaction()
	if !parallel {
		if err = a.discardPending(pending, turn, events); err != nil {
			return
		}
	}
	// After a compaction inside the turn, only that pass compacts again.
	settled := loop.compactedMidTurn && !a.compactionRequestedNow()
	request = a.interactionRequest(turn.System, turn.History, loop.tools, toolPolicy)
	if parallel && !loop.compactedMidTurn && *pending == nil {
		*pending = a.context.StartBackgroundCompaction(ctx, request, turn.Store.Records(), loop.start, events)
	}
	if !parallel && !settled {
		if request, err = a.prepareRequest(ctx, request, turn, events); err != nil {
			return
		}
	}
	if err = request.CheckBudget(info); err != nil {
		return
	}
	if !parallel && !settled {
		if err = a.commitContext(ctx, request, turn, events); err != nil {
			return
		}
	}
	if view, err = a.modelView(request); err != nil {
		return
	}
	if check, ok := loop.verification.successfulCheck(); ok && !loop.reminderSent && loop.requests-check >= completionReminderAfter {
		reminded := view
		reminded.Messages = append(slices.Clip(view.Messages), models.UserMessage(completionReminder))
		if reminded.CheckBudget(info) == nil {
			view, loop.reminderSent = reminded, true
		}
	}
	err = view.CheckBudget(info)
	return
}

// completeWithRecovery retries once after a context-limit rejection.
func (a *Agent) completeWithRecovery(ctx context.Context, loop *regularLoop, prepared, view models.Request, turn *Turn, events chan<- Event, pending **BackgroundCompaction) (completion, error) {
	out, err := a.complete(ctx, view, turn.Store, events, &loop.continuations, "main")
	if !isContextLimit(err) {
		return out, err
	}
	loop.recovered = true
	if err := a.discardPending(pending, turn, events); err != nil {
		return out, err
	}
	if err := notice(events, compactingNotice); err != nil {
		return out, err
	}
	retry, err := a.recoverContext(ctx, prepared, turn, events)
	if err != nil {
		return out, err
	}
	// The continuation is context, not a prompt. A user message here would open
	// a page before the timing of this turn is written.
	continuation := models.UserMessage(RecoveryContinuationPrompt)
	if err := appendValue(turn.Store, ContinuationRecord(RecoveryContinuationPrompt)); err != nil {
		return out, err
	}
	turn.History = append(turn.History, continuation)
	retry.Messages = append(slices.Clip(retry.Messages), continuation)
	info := a.provider.Model()
	if limit := min(info.OutputTokens, info.ContextTokens/8, 32_768); limit > 0 {
		retry.MaxOutputTokens = min(retry.MaxOutputTokens, limit)
	}
	if err := retry.CheckBudget(info); err != nil {
		return out, err
	}
	if err := notice(events, continuedNotice); err != nil {
		return out, err
	}
	out, err = a.complete(ctx, retry, turn.Store, events, &loop.continuations, "context_retry")
	if isContextLimit(err) {
		// The provider's explanation stays visible.
		err = fmt.Errorf("%w: %v", ErrContextLimit, err)
	}
	return out, err
}

// rejectTruncatedCalls gives an error result to each call of a truncated reply,
// without approvals, hooks or execution.
func rejectTruncatedCalls(calls []models.ToolCall, turn *Turn, events chan<- Event) error {
	recorded := map[string]bool{}
	for _, call := range calls {
		if call.ID == "" || recorded[call.ID] {
			continue
		}
		recorded[call.ID] = true
		output := fmt.Sprintf("Tool call %q was not executed: the response hit the output token limit, so its arguments may be truncated. Re-issue the tool call with complete arguments.", call.Name)
		if err := recordOutcomes(turn, []models.ToolCall{call}, func(models.ToolCall) string { return output }); err != nil {
			return err
		}
		if err := emit(events, protocol.ToolStartedEvent{ID: call.ID, Name: call.Name, Arguments: call.Arguments}); err != nil {
			return err
		}
		if err := emit(events, protocol.ToolFinishedEvent{ID: call.ID, Output: output, IsError: true}); err != nil {
			return err
		}
	}
	return nil
}

// groupEnd is the end of the group at start. Adjacent parallel-safe read-only
// calls share a group. Each other call runs alone.
func groupEnd(tools toolSet, calls []models.ToolCall, start int) int {
	concurrent := func(call models.ToolCall) bool {
		tool, ok := tools[call.Name]
		return ok && tool.ReadOnly() && parallelSafe(tool)
	}
	end := start + 1
	if concurrent(calls[start]) {
		for end < len(calls) && concurrent(calls[end]) {
			end++
		}
	}
	return end
}

// runCalls runs the calls of one reply in groups and tracks the changes.
func (a *Agent) runCalls(ctx context.Context, loop *regularLoop, calls []models.ToolCall, turn *Turn, events chan<- Event) error {
	emitAll := func(list []Event) error {
		for _, event := range list {
			if err := emit(events, event); err != nil {
				return err
			}
		}
		return nil
	}
	tracker := loop.verification
	for start := 0; start < len(calls); {
		end := groupEnd(loop.tools, calls, start)
		before := len(turn.History)
		input, configuration, environment := a.signatures(turn, loop.tools, a.Policy())
		if err := emitAll(slices.Concat(
			tracker.sync(inputState, input),
			tracker.sync(configurationState, configuration),
			tracker.sync(environmentState, environment),
		)); err != nil {
			return err
		}
		refused, err := a.executeGroup(ctx, calls[start:end], loop.tools, loop.seen, turn, events, loop.early)
		if err != nil {
			status := interruptedStatus(ctx, err)
			observed := tracker.observeGroup(calls[start:end], turn.History[before:], loop.requests, status)
			for _, event := range append(observed, tracker.observeUnexecuted(calls[end:], status)...) {
				offer(events, event)
			}
			return err
		}
		if refused != nil {
			if err := recordBlocked(turn, calls[start:], refused.callID, refused.reason); err != nil {
				return err
			}
			return emitAll(tracker.observeGroup(calls[start:], turn.History[before:], loop.requests, statusDenied))
		}
		if err := emitAll(tracker.observeGroup(calls[start:end], turn.History[before:], loop.requests, "")); err != nil {
			return err
		}
		start = end
	}
	return nil
}
