// The slim agent loop and the slim context.

package agent

import (
	"context"
	"encoding/json/jsontext"
	"fmt"
	"slices"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

type slimLoop struct {
	tools    toolSet
	identity jsontext.Value
	// context reports the slim context, which sends view.
	context          bool
	view             []models.Message
	start, viewStart int // of the interaction
	seen             map[string]bool
	retry            int
	recovered        bool
	midTurn          bool
	toolsRan         bool
	compactedMidTurn bool
	background       bool
}

func (a *Agent) startSlim(turn *Turn, events chan<- Event) (*slimLoop, error) {
	tools := a.tools()
	request := a.interactionRequest(turn.System, turn.History, tools, a.Policy())
	if err := request.CheckImages(); err != nil {
		return nil, err
	}
	loop := &slimLoop{
		tools: tools, identity: a.requestIdentity(request),
		context: a.composition.Source("context") == SourceSlim,
		start:   len(turn.History) - 1, seen: seenCalls(turn.History),
		midTurn: true, background: true,
	}
	if !loop.context {
		loop.view = slices.Clone(turn.History)
		return loop, nil
	}
	entries, count := sessionState(turn.Store.Records(), turn.History, loop.identity)
	view, invalid, err := restoreSlimView(entries, turn.History, count)
	if err != nil {
		return nil, stopped(err.Error())
	}
	loop.view, loop.viewStart = view, max(len(view)-(len(turn.History)-loop.start), 0)
	if invalid {
		return loop, notice(events, "Invalid Spore context projection ignored. Continuing with saved history.")
	}
	return loop, nil
}

func (a *Agent) runSlim(ctx context.Context, turn *Turn, events chan<- Event, promptID uint64, pending **BackgroundCompaction) (string, error) {
	loop, err := a.startSlim(turn, events)
	if err != nil {
		return "", err
	}
	for {
		if ctx.Err() != nil {
			return "", cancelledError(ctx)
		}
		if loop.toolsRan {
			var slim *slimView
			if loop.context {
				slim = &slimView{&loop.view, loop.identity}
			}
			compacted, err := a.compactMidTurn(ctx, slim, &loop.midTurn, pending, turn, loop.tools, a.Policy(), events)
			if err != nil {
				return "", err
			}
			if compacted {
				loop.background, loop.compactedMidTurn = false, true
			}
		}
		before := len(turn.History)
		if err := a.emitSteering(promptID, turn, events); err != nil {
			return "", err
		}
		loop.view = append(loop.view, turn.History[before:]...)
		toolPolicy := a.Policy()
		request, err := a.slimRequest(ctx, loop, turn, events, toolPolicy, pending)
		if err != nil {
			return "", err
		}
		reply, err := a.streamReply(ctx, request, events, "pi_main", turn.Store)
		if err != nil {
			if err := a.slimFailure(ctx, err, loop, turn, events, toolPolicy, pending); err != nil {
				return "", err
			}
			continue
		}
		if err := a.acceptReply(loop, reply, turn, events); err != nil {
			return "", err
		}
		parallel := loop.background && a.parallelCompaction()
		switch {
		case !parallel:
			if err := a.discardPending(pending, turn, events); err != nil {
				return "", err
			}
		case loop.context:
			next := a.interactionRequest(turn.System, loop.view, loop.tools, toolPolicy)
			a.startSlimJob(ctx, pending, loop.view, loop.viewStart, next)
		default:
			a.startAutoCompaction(ctx, turn, events, loop.tools, toolPolicy, loop.start, pending)
		}
		if len(reply.ToolCalls) == 0 {
			if a.steering.pending() {
				continue
			}
			if err := a.finishSlim(ctx, loop, turn, events, toolPolicy, parallel, pending); err != nil {
				return "", err
			}
			return reply.Text, nil
		}
		if err := a.slimCalls(ctx, loop, reply.ToolCalls, turn, events); err != nil {
			return "", err
		}
	}
}

// slimRequest builds the next request and runs the compaction that it needs.
func (a *Agent) slimRequest(ctx context.Context, loop *slimLoop, turn *Turn, events chan<- Event, toolPolicy policy.ToolPolicy, pending **BackgroundCompaction) (models.Request, error) {
	history := turn.History
	if loop.context {
		history = loop.view
	}
	request := a.interactionRequest(turn.System, history, loop.tools, toolPolicy)
	parallel := loop.background && a.parallelCompaction()
	if !parallel {
		if err := a.discardPending(pending, turn, events); err != nil {
			return request, err
		}
	}
	switch {
	case loop.context:
		if parallel {
			a.startSlimJob(ctx, pending, loop.view, loop.viewStart, request)
		} else if !loop.compactedMidTurn && a.slimCompactionNeeded(request) {
			if _, err := a.compactSlimView(ctx, &loop.view, turn, events, loop.identity); err != nil {
				return request, err
			}
			loop.background = false
			request.Messages = slices.Clone(loop.view)
		}
		return request, nil
	case parallel:
		if *pending == nil {
			*pending = a.context.StartBackgroundCompaction(ctx, request, turn.Store.Records(), loop.start, events)
		}
		return a.modelView(request)
	case !loop.compactedMidTurn:
		request, err := a.prepareRequest(ctx, request, turn, events)
		if err != nil {
			return request, err
		}
		if err := a.commitContext(ctx, request, turn, events); err != nil {
			return request, err
		}
		return a.modelView(request)
	}
	return request, nil
}

// slimFailure recovers from a context limit or waits for a retry. An error ends
// the turn.
func (a *Agent) slimFailure(ctx context.Context, failure error, loop *slimLoop, turn *Turn, events chan<- Event, toolPolicy policy.ToolPolicy, pending **BackgroundCompaction) error {
	if !loop.recovered && isContextLimit(failure) {
		loop.background = false
		if err := a.discardPending(pending, turn, events); err != nil {
			return err
		}
		var recovered bool
		var err error
		if loop.context {
			recovered, err = a.compactSlimView(ctx, &loop.view, turn, events, loop.identity)
		} else {
			_, err = a.recoverContext(ctx, a.interactionRequest(turn.System, turn.History, loop.tools, toolPolicy), turn, events)
			recovered = err == nil
		}
		if err != nil {
			return err
		}
		if recovered {
			loop.recovered = true
			return nil
		}
	}
	model, ok := modelError(failure)
	if !ok || sessionError(failure) == "" || model.IsContextLimit() || loop.retry >= a.retries {
		return failure
	}
	loop.retry++
	if err := record(turn.Store, map[string]any{"type": "pi_runtime", "event": map[string]any{"type": "auto_retry_start", "attempt": loop.retry}}); err != nil {
		return err
	}
	if err := notice(events, fmt.Sprintf("spore-slim: auto_retry_start (%d)", loop.retry)); err != nil {
		return err
	}
	if !sleep(ctx, slimBackoff(loop.retry)) {
		return cancelledError(ctx)
	}
	return nil
}

// acceptReply saves the reply after its safety checks.
func (a *Agent) acceptReply(loop *slimLoop, reply models.Reply, turn *Turn, events chan<- Event) error {
	if loop.retry > 0 {
		if err := record(turn.Store, map[string]any{"type": "pi_runtime", "event": map[string]any{"type": "auto_retry_end", "success": true}}); err != nil {
			return err
		}
		loop.retry = 0
	}
	if err := a.recordReply(reply, "pi_main", turn.Store, events); err != nil {
		return err
	}
	// Never authorize the arguments of a truncated reply.
	if reply.Truncated {
		return ErrIncompleteResponse
	}
	ids := map[string]bool{}
	for _, call := range reply.ToolCalls {
		if call.ID == "" || ids[call.ID] || loop.seen[call.ID] {
			return stopped("Spore received a duplicate or empty tool call ID.")
		}
		ids[call.ID] = true
	}
	assistant := models.AssistantMessage(reply, a.reasoningTrace.Load())
	if err := record(turn.Store, map[string]any{"type": "message", "message": assistant}); err != nil {
		return err
	}
	turn.History = append(turn.History, assistant)
	loop.view = append(loop.view, assistant)
	return nil
}

// slimCalls runs the calls in order. A denial blocks each later call.
func (a *Agent) slimCalls(ctx context.Context, loop *slimLoop, calls []models.ToolCall, turn *Turn, events chan<- Event) error {
	before := len(turn.History)
	blocked, isBlocked := "", false
	for _, call := range calls {
		one := []models.ToolCall{call}
		var err error
		switch {
		case isBlocked:
			loop.seen[call.ID] = true
			err = recordBlocked(turn, one, "", blocked)
		case loop.tools[call.Name] == nil:
			// An unknown tool gets an error result. It never reaches a host
			// operation.
			loop.seen[call.ID] = true
			err = recordBlocked(turn, one, call.ID, fmt.Sprintf("unknown tool %q", call.Name))
		default:
			var refused *denial
			if refused, err = a.executeGroup(ctx, one, loop.tools, loop.seen, turn, events, nil); err == nil && refused != nil {
				err = recordBlocked(turn, one, refused.callID, refused.reason)
				blocked, isBlocked = refused.reason, true
			}
		}
		if err != nil {
			return err
		}
	}
	loop.view = append(loop.view, turn.History[before:]...)
	loop.toolsRan = true
	return nil
}

func (a *Agent) slimLimits() (keep, summary int) {
	if trigger, ok := a.compactionPolicy(); ok {
		return int(trigger.KeepRecentTokens), int(trigger.SummaryTokens)
	}
	return PiKeepRecentTokens, PiSummaryTokens
}

func (a *Agent) slimCompactionNeeded(request models.Request) bool {
	if trigger, ok := a.compactionPolicy(); ok {
		return trigger.ShouldCompact(request)
	}
	return ShouldCompact(request.Messages, int(a.provider.Model().ContextTokens), PiReserveTokens)
}

// startSlimJob summarizes the view before the current interaction while the
// turn runs.
func (a *Agent) startSlimJob(ctx context.Context, pending **BackgroundCompaction, view []models.Message, viewStart int, request models.Request) {
	if *pending != nil || viewStart == 0 || a.context == nil || !a.slimCompactionNeeded(request) {
		return
	}
	keep, summaryTokens := a.slimLimits()
	prefix := slices.Clone(view[:viewStart])
	plan := PrepareCompaction(prefix, keep, int(a.provider.Model().OutputTokens), summaryTokens)
	if plan == nil {
		return
	}
	provider := a.provider
	if other := provider.WithoutReasoning(); other != nil {
		provider = other
	}
	ctx, cancel := context.WithCancel(ctx)
	results := make(chan CompactionResult, 1)
	go func() {
		defer close(results)
		// A panic closes the channel, which the waiter reports.
		defer func() { _ = recover() }()
		var out CompactionResult
		var summaries []string
		for _, summary := range plan.Requests {
			reply, err := SummaryReply(ctx, provider, summary, &out.Usage)
			if err != nil {
				out.Err = err
				break
			}
			summaries = append(summaries, reply.Text)
		}
		if out.Err == nil && ctx.Err() != nil {
			out.Err = models.ErrCancelled
		}
		if out.Err == nil {
			out.Prepared = &PreparedCompaction{Prefix: plan.Finish(prefix, summaries), Summary: summaries[len(summaries)-1]}
		}
		results <- out
	}()
	*pending = NewBackgroundCompaction(results, cancel)
}

// commitSlimView saves a new slim projection.
func (a *Agent) commitSlimView(view *[]models.Message, messages []models.Message, turn *Turn, events chan<- Event, identity jsontext.Value) error {
	tokens := uint64(a.CompactedRequest(turn.System, messages).EstimatedTokens())
	saved, err := a.SlimCheckpointRecord(identity, turn.Store.Records(), turn.History, messages)
	if err != nil {
		return stopped(err.Error())
	}
	object := members(saved)
	object["context_tokens"] = mustEncode(tokens)
	if err := appendValue(turn.Store, mustEncode(object)); err != nil {
		return err
	}
	*view = messages
	if a.context != nil {
		a.context.ResetCompactionMeasurement()
	}
	return emit(events, protocol.ContextSizeEvent{Tokens: tokens})
}

func (a *Agent) finishSlim(ctx context.Context, loop *slimLoop, turn *Turn, events chan<- Event, toolPolicy policy.ToolPolicy, parallel bool, pending **BackgroundCompaction) error {
	switch {
	case loop.context && parallel:
		prepared, err := a.awaitPending(ctx, turn, events, pending)
		if err != nil || prepared == nil {
			return err
		}
		messages := append(slices.Clone(prepared.Prefix), loop.view[loop.viewStart:]...)
		return a.commitSlimView(&loop.view, messages, turn, events, loop.identity)
	case loop.context:
		if a.slimCompactionNeeded(a.interactionRequest(turn.System, loop.view, loop.tools, toolPolicy)) {
			_, err := a.compactSlimView(ctx, &loop.view, turn, events, loop.identity)
			return err
		}
		return nil
	case parallel:
		return a.finishBackground(ctx, turn, loop.tools, toolPolicy, events, loop.start, pending)
	}
	return a.finishInteraction(ctx, turn, loop.tools, toolPolicy, events)
}

// compactSlimView replaces the older part of the view with a summary. It
// reports false when there is nothing to replace.
func (a *Agent) compactSlimView(ctx context.Context, view *[]models.Message, turn *Turn, events chan<- Event, identity jsontext.Value) (bool, error) {
	keep, summaryTokens := a.slimLimits()
	plan := PrepareCompaction(*view, keep, int(a.provider.Model().OutputTokens), summaryTokens)
	if plan == nil {
		return false, nil
	}
	var summaries []string
	for _, request := range plan.Requests {
		retried, attempt := false, 0
		for {
			reply, err := a.streamReply(ctx, request, events, "pi_summary", turn.Store)
			if err != nil {
				if model, ok := modelError(err); ok && model.CanRetry() && attempt < a.retries {
					attempt++
					if !sleep(ctx, slimBackoff(attempt)) {
						return false, cancelledError(ctx)
					}
					continue
				}
				return false, err
			}
			if err := a.recordReply(reply, "pi_summary", turn.Store, events); err != nil {
				return false, err
			}
			if !retried {
				if _, next, ok := SummaryRetry(a.provider, request, reply); ok {
					request, retried = next, true
					continue
				}
			}
			if err := ValidateSummary(reply); err != nil {
				return false, err
			}
			summaries = append(summaries, reply.Text)
			break
		}
	}
	if ctx.Err() != nil {
		return false, cancelledError(ctx)
	}
	err := a.commitSlimView(view, plan.Finish(*view, summaries), turn, events, identity)
	return err == nil, err
}
