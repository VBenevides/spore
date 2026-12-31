// Authorization and execution of tool calls. Calls that change something are
// ordering barriers. Adjacent parallel-safe read-only calls run together, but
// their records and events keep the order of the reply.

package agent

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const maxToolResultBytes = 65_536

const abortGrace = time.Second

type toolResult struct {
	output string
	err    error
	ms     uint64
}

func (a *Agent) runTool(ctx context.Context, tool Tool, call models.ToolCall) toolResult {
	started := time.Now()
	output, err := tool.Execute(ctx, call.Arguments, a.environment)
	return toolResult{output, err, uint64(time.Since(started).Milliseconds())}
}

// spawnTool runs a call that holds a permit. A panic becomes a failed result.
func (a *Agent) spawnTool(ctx context.Context, tool Tool, call models.ToolCall, failure string) <-chan toolResult {
	done := make(chan toolResult, 1)
	permits := a.permits
	go func() {
		result := toolResult{err: &sandbox.Error{Kind: sandbox.KindFailed, Message: failure}}
		defer func() {
			_ = recover()
			<-permits
			done <- result
		}()
		result = a.runTool(ctx, tool, call)
	}()
	return done
}

// earlyRun is a read-only call that started before its records. It counts only
// when the final call is the same.
type earlyRun struct {
	call   models.ToolCall
	cancel context.CancelFunc
	done   <-chan toolResult
}

// abort cancels the run and waits for it. A goroutine cannot be killed, so a
// tool that ignores the cancellation is left behind after abortGrace. Only
// read-only tools start early. Such a run keeps its permit until it returns.
func (r *earlyRun) abort() {
	r.cancel()
	select {
	case <-r.done:
	case <-time.After(abortGrace):
	}
}

type earlyStarts struct{ runs map[string]*earlyRun }

func (e *earlyStarts) take(call models.ToolCall) *earlyRun {
	if e == nil {
		return nil
	}
	run := e.runs[call.ID]
	if run == nil {
		return nil
	}
	delete(e.runs, call.ID)
	if run.call.Name != call.Name || !bytes.Equal(run.call.Arguments, call.Arguments) {
		run.abort()
		return nil
	}
	return run
}

// close aborts the runs that no call took.
func (e *earlyStarts) close() {
	if e == nil {
		return
	}
	for id, run := range e.runs {
		delete(e.runs, id)
		run.abort()
	}
}

func arguments(call models.ToolCall) map[string]any {
	var out map[string]any
	if call.Arguments.Kind() != '{' || json.Unmarshal(call.Arguments, &out) != nil {
		return nil
	}
	return out
}

// startEarly starts the first calls of a complete reply that can start before
// their preflight records. It stops at the first call that cannot.
func (a *Agent) startEarly(ctx context.Context, calls []models.ToolCall) *earlyStarts {
	early := &earlyStarts{runs: map[string]*earlyRun{}}
	for _, call := range calls {
		if call.ID == "" || call.Arguments.Kind() != '{' || early.runs[call.ID] != nil {
			break
		}
		tool, ok := a.tools()[call.Name]
		if !ok || !tool.ReadOnly() || !parallelSafe(tool) || !earlyStart(tool) {
			break
		}
		if normalizer, ok := tool.(ArgumentNormalizer); ok {
			normalized, err := normalizer.NormalizeArguments(call.Arguments)
			if err != nil {
				break
			}
			call.Arguments = normalized
		}
		toolPolicy, parsed := a.Policy(), arguments(call)
		if !isAdvertised(call.Name, tool, toolPolicy) || toolPolicy.AuthorizeCall(ctx, call.Name, true, parsed) != nil {
			break
		}
		if decision, guarded := toolPolicy.GuardDecision(call.Name, parsed); guarded && decision.Action != policy.GuardAllow {
			break
		}
		// A call without a free permit waits in its group, in call order.
		select {
		case a.permits <- struct{}{}:
		default:
			return early
		}
		child, cancel := context.WithCancel(ctx)
		early.runs[call.ID] = &earlyRun{call, cancel, a.spawnTool(child, tool, call, "early tool task failed")}
	}
	return early
}

// denial is a call that the policy or the guard refused. The model gets a
// result, and the turn continues.
type denial struct{ callID, reason string }

// preflight checks one call: the mode, the guard, the approvals and the hooks.
// It returns the tool or a denial.
func (a *Agent) preflight(ctx context.Context, call *models.ToolCall, tools toolSet, seen map[string]bool, turn *Turn, events chan<- Event) (Tool, *denial, error) {
	if ctx.Err() != nil {
		return nil, nil, cancelledError(ctx)
	}
	if call.ID == "" || seen[call.ID] {
		return nil, nil, stopped("duplicate or empty tool call id; execution refused")
	}
	seen[call.ID] = true
	tool, ok := tools[call.Name]
	if !ok {
		return nil, nil, stopped(fmt.Sprintf("unknown tool %q", call.Name))
	}
	if normalizer, ok := tool.(ArgumentNormalizer); ok {
		normalized, err := normalizer.NormalizeArguments(call.Arguments)
		if err != nil {
			return nil, &denial{call.ID, err.Error()}, nil
		}
		call.Arguments = normalized
	}
	// The live policy: a mode change applies to the next call, also in a turn
	// that runs.
	toolPolicy, parsed := a.Policy(), arguments(*call)
	write := call.Name == "write" || call.Name == "edit"
	if err := toolPolicy.AuthorizeCall(ctx, call.Name, tool.ReadOnly(), parsed); err != nil {
		// PLAN offers write and edit, so a target outside the plan directory is
		// a refused call, not the end of the turn.
		if errors.Is(err, policy.ErrDenied) && toolPolicy.PlanWrites() && write {
			return nil, &denial{call.ID, strings.TrimPrefix(err.Error(), policy.ErrDenied.Error()+": ")}, nil
		}
		return nil, nil, err
	}
	approve := func(ask *policy.Ask) error {
		receipt, err := a.approvals.Request(ctx, *call, ask, events)
		if err != nil {
			return err
		}
		if ctx.Err() != nil {
			return sandbox.ErrCancelled
		}
		return record(turn.Store, map[string]any{"type": "tool_approval", "tool_id": call.ID, "receipt": receipt})
	}
	// The guard runs before any prompt. An uncertain call fails closed when no
	// gate can ask.
	if decision, guarded := toolPolicy.GuardDecision(call.Name, parsed); guarded {
		switch decision.Action {
		case policy.GuardAllow:
		case policy.GuardDeny:
			return nil, &denial{call.ID, decision.Reason}, nil
		case policy.GuardAsk:
			if a.approvals == nil {
				return nil, nil, stopped("approval required: " + strings.Join(decision.Ask.Reasons, "; "))
			}
			if err := approve(decision.Ask); err != nil {
				return nil, nil, err
			}
		default:
			return nil, nil, stopped("unknown guard decision")
		}
	}
	// A mutating tool can also need one approval for each call.
	if (toolPolicy.Mode() == policy.ModeExec || write) && !tool.ReadOnly() &&
		toolPolicy.UniformApprovals() && a.approvals != nil {
		if err := approve(nil); err != nil {
			return nil, nil, err
		}
	}
	if call.Arguments.Kind() != '{' {
		return nil, nil, stopped("tool arguments must be a complete JSON object")
	}
	for _, hook := range a.hooks() {
		if err := hook.BeforeToolCall(ctx, *call); err != nil {
			return nil, nil, err
		}
	}
	return tool, nil, nil
}

// recordOutcomes saves an error result for each call that did not run.
func recordOutcomes(turn *Turn, calls []models.ToolCall, text func(models.ToolCall) string) error {
	recorded := map[string]bool{}
	for _, call := range calls {
		if call.ID == "" || recorded[call.ID] {
			continue
		}
		recorded[call.ID] = true
		message := models.ToolMessage(call.ID, text(call), true)
		if err := record(turn.Store, map[string]any{"type": "tool_outcome", "id": call.ID, "message": message}); err != nil {
			return err
		}
		turn.History = append(turn.History, message)
	}
	return nil
}

// recordBlocked records the refused call and each call after it, so that the
// next request has a result for every call.
func recordBlocked(turn *Turn, calls []models.ToolCall, deniedID, reason string) error {
	return recordOutcomes(turn, calls, func(call models.ToolCall) string {
		if call.ID == deniedID {
			return "tool call not executed: execution denied: " + reason
		}
		return "tool call not executed because another call in the same reply was denied: " + reason
	})
}

type preparedCall struct {
	call models.ToolCall
	tool Tool
}

// executeGroup checks and runs one group. A group with more than one call holds
// only parallel-safe read-only calls.
func (a *Agent) executeGroup(ctx context.Context, calls []models.ToolCall, tools toolSet, seen map[string]bool, turn *Turn, events chan<- Event, early *earlyStarts) (*denial, error) {
	if len(calls) == 0 {
		return nil, nil
	}
	if ctx.Err() != nil {
		return nil, cancelledError(ctx)
	}
	// Each call passes its checks before the first one starts.
	var prepared []preparedCall
	for _, call := range calls {
		checked := protocol.Trace(protocol.TraceToolRun)
		tool, refused, err := a.preflight(ctx, &call, tools, seen, turn, events)
		checked()
		if err != nil {
			// The reply is saved, so each call needs an outcome.
			text := "tool call not executed: " + err.Error()
			if failure := recordOutcomes(turn, calls, func(models.ToolCall) string { return text }); failure != nil {
				return nil, failure
			}
			return nil, err
		}
		if refused != nil {
			return refused, nil
		}
		prepared = append(prepared, preparedCall{call, tool})
	}
	for _, p := range prepared {
		if err := record(turn.Store, map[string]any{"type": "tool_intent", "id": p.call.ID, "name": p.call.Name}); err != nil {
			return nil, err
		}
		if err := emit(events, protocol.ToolStartedEvent{ID: p.call.ID, Name: p.call.Name, Arguments: p.call.Arguments}); err != nil {
			return nil, err
		}
	}
	// The call records must survive a power loss before a tool changes state.
	changes := func(p preparedCall) bool { return !p.tool.ReadOnly() || !parallelSafe(p.tool) }
	if journal, ok := turn.Store.(syncGrouper); ok && slices.ContainsFunc(prepared, changes) {
		if err := journal.Sync(); err != nil {
			return nil, &StorageError{err}
		}
	}
	ran := protocol.Trace(protocol.TraceToolRun)
	results, err := a.runPrepared(ctx, prepared, early)
	ran()
	if err != nil {
		return nil, err
	}
	for i, p := range prepared {
		finished := protocol.Trace(protocol.TraceToolRun)
		err := a.finishCall(ctx, p.call, results[i], turn, events)
		finished()
		if err != nil {
			return nil, err
		}
	}
	return nil, nil
}

// runPrepared runs the calls and uses the early runs. A cancellation returns no
// results, after each task stopped.
func (a *Agent) runPrepared(ctx context.Context, prepared []preparedCall, early *earlyStarts) ([]toolResult, error) {
	results := make([]toolResult, len(prepared))
	runs := make([]*earlyRun, len(prepared))
	for i, p := range prepared {
		runs[i] = early.take(p.call)
	}
	abort := func() ([]toolResult, error) {
		for _, run := range runs {
			if run != nil {
				run.abort()
			}
		}
		return nil, cancelledError(ctx)
	}
	switch {
	case len(prepared) == 1 && runs[0] == nil:
		results[0] = a.runTool(ctx, prepared[0].tool, prepared[0].call)
		return results, nil
	case len(prepared) > 1:
		var queued sync.WaitGroup
		for i, p := range prepared {
			if runs[i] != nil {
				continue
			}
			select {
			case a.permits <- struct{}{}:
			case <-ctx.Done():
				queued.Wait()
				return abort()
			}
			// The select can take a permit after a cancellation.
			if ctx.Err() != nil {
				<-a.permits
				queued.Wait()
				return abort()
			}
			done := a.spawnTool(ctx, p.tool, p.call, "tool task failed")
			queued.Go(func() { results[i] = <-done })
		}
		queued.Wait()
		if ctx.Err() != nil {
			return abort()
		}
	}
	for i, run := range runs {
		if run == nil {
			continue
		}
		// A finished run keeps its result, also after a cancellation.
		select {
		case results[i] = <-run.done:
		default:
			select {
			case results[i] = <-run.done:
			case <-ctx.Done():
				return abort()
			}
		}
		run.cancel()
		runs[i] = nil
	}
	return results, nil
}

// finishCall saves and announces one result.
func (a *Agent) finishCall(ctx context.Context, call models.ToolCall, result toolResult, turn *Turn, events chan<- Event) error {
	output, isError := result.output, result.err != nil
	if isError {
		output = result.err.Error()
	}
	if len(output) > maxToolResultBytes {
		end := maxToolResultBytes
		for end > 0 && !utf8.RuneStart(output[end]) {
			end--
		}
		output = output[:end] + "\n[tool result truncated]"
	}
	message := models.ToolMessage(call.ID, output, isError)
	if err := record(turn.Store, map[string]any{"type": "tool_outcome", "id": call.ID, "message": message}); err != nil {
		return err
	}
	turn.History = append(turn.History, message)
	if err := emit(events, protocol.ToolFinishedEvent{ID: call.ID, Output: output, IsError: isError}); err != nil {
		return err
	}
	if err := emit(events, protocol.ToolTimingEvent{ID: call.ID, Name: call.Name, DurationMS: result.ms}); err != nil {
		return err
	}
	for _, hook := range a.hooks() {
		hook.AfterToolCall(ctx, call, output, isError)
	}
	return nil
}

// Exec runs a shell command of the user with the live bash tool, policy,
// approvals and hooks. It sends no request and adds no model message.
func (a *Agent) Exec(ctx context.Context, command string, turn *Turn, events chan<- Event) (string, error) {
	if strings.TrimSpace(command) == "" || len(command) > 16_384 || strings.ContainsRune(command, 0) {
		return "", stopped("invalid exec command")
	}
	call := models.ToolCall{
		ID:        fmt.Sprintf("exec-%d", a.nextRequest.Add(1)-1),
		Name:      "bash",
		Arguments: mustEncode(map[string]any{"command": command, "reduce_output": false}),
	}
	tool, refused, err := a.preflight(ctx, &call, a.tools(), map[string]bool{}, turn, events)
	if err != nil {
		return "", err
	}
	if refused != nil {
		return "", stopped("guard denied tool call: " + refused.reason)
	}
	if err := record(turn.Store, map[string]any{"type": "exec_intent", "id": call.ID, "command": command}); err != nil {
		return "", err
	}
	output, err := tool.Execute(ctx, call.Arguments, a.environment)
	shown := output
	if err != nil {
		shown = err.Error()
	}
	if failure := record(turn.Store, map[string]any{"type": "exec_outcome", "id": call.ID, "output": shown, "is_error": err != nil}); failure != nil {
		return "", failure
	}
	for _, hook := range a.hooks() {
		hook.AfterToolCall(ctx, call, shown, err != nil)
	}
	return output, err
}
