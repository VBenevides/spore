// Provider streaming with retries, continuations and side completions.

package agent

import (
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"math/bits"
	"slices"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	// A truncated text answer is continued at most this many times per turn.
	maxContinuations   = 2
	continuationPrompt = "Continue exactly where the previous response stopped. Do not repeat text already produced. Output only the continuation."
	maxSideReplyBytes  = 1_048_576
)

// partialReply is what the current attempt received.
type partialReply struct {
	text, reasoning []byte
	thinking        bool
	// The last response status and allowed headers, for diagnostics.
	status  *int
	headers map[string]string
}

// providerCall is one request of the agent, with its retries.
type providerCall struct {
	a             *Agent
	ctx           context.Context
	events        chan<- Event
	store         SessionStore
	purpose       string
	id            uint64
	started       time.Time
	firstResponse *uint64

	partial                 partialReply
	keptText, keptReasoning string
	repairRequested         bool
	attempt                 int
}

func (c *providerCall) elapsed() uint64 { return uint64(time.Since(c.started).Milliseconds()) }

func (c *providerCall) handle(event models.Event) error {
	switch event := event.(type) {
	case models.RouteEvent:
		var thinking *string
		if event.Thinking != nil {
			name := event.Thinking.String()
			thinking = &name
		}
		window := uint64(event.ContextTokens)
		return emit(c.events, protocol.RouteEvent{
			Provider: event.Provider, Model: event.Model, Role: event.Role,
			Thinking: thinking, ContextTokens: &window,
		})
	case models.ActivityEvent:
		return emit(c.events, protocol.RequestActivityEvent{Activity: event.Activity})
	case models.RequestSentEvent:
		if err := emit(c.events, protocol.RequestActivityEvent{Activity: protocol.WaitingForModel}); err != nil {
			return err
		}
		return emit(c.events, protocol.RequestSentEvent{RequestID: c.id, ElapsedMS: c.elapsed()})
	case models.ResponseHeadersEvent:
		c.partial.status, c.partial.headers = &event.Status, event.Headers
		return emit(c.events, protocol.RequestHeadersEvent{
			RequestID: c.id, Status: uint16(event.Status), Retries: uint(event.Retries), Headers: event.Headers,
		})
	case models.ToolCallNamedEvent:
		// The arguments are still arriving. Load the parser that checks them.
		if strings.EqualFold(event.Name, "bash") {
			policy.WarmShellParser()
		}
		return nil
	case models.FirstResponseEvent:
		if c.firstResponse != nil {
			return nil
		}
		elapsed := c.elapsed()
		c.firstResponse = &elapsed
		return emit(c.events, protocol.RequestFirstResponseEvent{RequestID: c.id, ElapsedMS: elapsed})
	case models.TextDeltaEvent:
		c.partial.thinking = false
		c.partial.text = append(c.partial.text, event.Text...)
		return emit(c.events, protocol.TextDeltaEvent{Text: event.Text})
	case models.ReasoningDeltaEvent:
		if !c.partial.thinking && event.Text != "" {
			c.partial.thinking = true
			if err := emit(c.events, protocol.RequestActivityEvent{Activity: protocol.Thinking}); err != nil {
				return err
			}
		}
		if c.a.reasoningTrace.Load() {
			c.partial.reasoning = append(c.partial.reasoning, event.Text...)
			return emit(c.events, protocol.ReasoningDeltaEvent{Text: event.Text})
		}
	}
	// A tool call can be incomplete when the reply reaches its token limit, so
	// no tool starts before the final stop reason.
	return nil
}

func (c *providerCall) persistPartial() error {
	if len(c.partial.reasoning) > 0 {
		if err := record(c.store, map[string]any{"type": "reasoning", "purpose": c.purpose, "text": string(c.partial.reasoning)}); err != nil {
			return err
		}
	}
	if len(c.partial.text) > 0 {
		return record(c.store, map[string]any{"type": "message", "message": models.AssistantText(string(c.partial.text))})
	}
	return nil
}

// receive runs the provider and handles its events. A panic of the provider
// moves to the caller.
func (c *providerCall) receive(provider models.Provider, request models.Request) (models.Reply, error) {
	ctx, cancel := context.WithCancel(c.ctx)
	events := make(chan models.Event, 32)
	var (
		reply    models.Reply
		err      error
		panicked any
	)
	done := make(chan struct{})
	go func() {
		defer close(done)
		defer func() { panicked = recover() }()
		reply, err = provider.Stream(ctx, request, events)
	}()
	// The provider stops before this function returns.
	defer func() {
		cancel()
		<-done
	}()
	cancelled := func() (models.Reply, error) {
		if err := c.persistPartial(); err != nil {
			return models.Reply{}, err
		}
		return models.Reply{}, cancelledError(c.ctx)
	}
	for {
		if c.ctx.Err() != nil {
			return cancelled()
		}
		select {
		case <-c.ctx.Done():
			return cancelled()
		case event := <-events:
			if err := c.handle(event); err != nil {
				return models.Reply{}, err
			}
		case <-done:
			if c.ctx.Err() != nil {
				return cancelled()
			}
			if panicked != nil {
				panic(panicked)
			}
			for len(events) > 0 {
				if err := c.handle(<-events); err != nil {
					return models.Reply{}, err
				}
			}
			return reply, err
		}
	}
}

// once is one attempt.
func (c *providerCall) once(request models.Request) (models.Reply, error) {
	request = c.a.withScreen(request)
	// The last safety net for paths that did not omit unsupported images.
	if !c.a.provider.SupportsImages() {
		request.StripImages()
	}
	var sizes map[string]uint64
	if c.a.requestDiagnostics.Load() {
		measured := protocol.Trace(protocol.TraceRequestBuild)
		sizes, _ = request.CompositionChars()
		measured()
	}
	provider := c.a.provider
	if c.purpose == "pi_summary" {
		if other := provider.WithoutReasoning(); other != nil {
			provider = other
		}
	}
	reply, err := c.receive(provider, request)
	var stop *StoppedError
	var storage *StorageError
	if errors.As(err, &stop) || errors.As(err, &storage) {
		return reply, err
	}
	if errors.Is(err, models.ErrCancelled) {
		if failure := c.persistPartial(); failure != nil {
			return reply, failure
		}
	}
	if sizes != nil {
		event := protocol.RequestCompositionEvent{RequestID: c.id, Purpose: c.purpose, Attempt: uint(c.attempt) + 1, Sizes: sizes}
		if err == nil {
			tokens := reply.Usage.PromptTokens()
			event.InputTokens = &tokens
		}
		if failure := emit(c.events, event); failure != nil {
			return reply, failure
		}
	}
	if err != nil {
		return reply, err
	}
	if c.purpose != "pi_summary" && len(reply.ToolCalls) == 0 && strings.TrimSpace(reply.Text) == "" {
		// An empty success is not the end of a task. Keep the billed usage and
		// retry before an empty message is saved.
		if err := record(c.store, map[string]any{"type": "usage", "usage": reply.Usage}); err != nil {
			return reply, err
		}
		if err := record(c.store, map[string]any{
			"type": "empty_reply", "request_id": c.id, "purpose": c.purpose, "stop_reason": reply.StopReason,
			"truncated": reply.Truncated, "output_tokens": reply.Usage.OutputTokens,
			"reasoning_bytes": len(reply.Reasoning), "has_provider_data": !isNull(reply.ProviderData),
			"http_status": c.partial.status, "headers": c.headers(),
		}); err != nil {
			return reply, err
		}
		if err := emit(c.events, usageEvent(reply.Usage)); err != nil {
			return reply, err
		}
		if c.a.context != nil {
			c.a.context.Observe(reply.Usage)
		}
		return reply, models.ErrEmptyReply
	}
	return reply, nil
}

func (c *providerCall) headers() map[string]string {
	if c.partial.headers == nil {
		return map[string]string{}
	}
	return c.partial.headers
}

func usageEvent(usage models.Usage) Event {
	return protocol.UsageEvent{
		InputTokens: usage.InputTokens, OutputTokens: usage.OutputTokens,
		CacheReadTokens: usage.CacheReadTokens, CacheWriteTokens: usage.CacheWriteTokens,
	}
}

// prependKept adds the text of earlier interrupted attempts to the reply.
func (c *providerCall) prependKept(reply *models.Reply) {
	reply.Text = c.keptText + reply.Text
	reply.Reasoning = c.keptReasoning + reply.Reasoning
	// Some routes replay the native items and not the text, so the kept text
	// must be an item too.
	if c.keptText == "" {
		return
	}
	item := mustEncode(map[string]any{
		"role": "assistant", "content": []any{map[string]any{"type": "output_text", "text": c.keptText}},
	})
	prepend := func(value jsontext.Value) (jsontext.Value, bool) {
		var items []jsontext.Value
		if value.Kind() != '[' || json.Unmarshal(value, &items) != nil {
			return nil, false
		}
		return mustEncode(slices.Insert(items, 0, item)), true
	}
	if items, ok := prepend(reply.ProviderData); ok {
		reply.ProviderData = items
	} else if object := members(reply.ProviderData); object != nil {
		if items, ok := prepend(object["items"]); ok {
			object["items"] = items
			reply.ProviderData = mustEncode(object)
		}
	}
}

func requestHashes(request models.Request) (string, string) {
	tools := slices.Clone(request.Tools)
	slices.SortStableFunc(tools, func(x, y models.ToolDefinition) int {
		if order := strings.Compare(x.Name, y.Name); order != 0 {
			return order
		}
		return strings.Compare(x.Description, y.Description)
	})
	for i := range tools {
		tools[i].Parameters = mustEncode(tools[i].Parameters)
	}
	schema, err := json.Marshal(tools, json.Deterministic(true))
	if err != nil {
		panic(err)
	}
	return fmt.Sprintf("%x", sha256.Sum256([]byte(request.System))), fmt.Sprintf("%x", sha256.Sum256(schema))
}

func retryReason(err *models.Error) string {
	switch err.Kind {
	case models.CredentialStoreBusy:
		return "credential store is busy"
	case models.EmptyReply:
		return "provider returned an empty final reply"
	case models.StreamIdleTimeout:
		return "provider stream is idle"
	case models.IncompleteToolCall:
		return "requesting complete JSON tool arguments"
	}
	return "temporary provider failure"
}

// sleep waits unless the turn is cancelled first.
func sleep(ctx context.Context, delay time.Duration) bool {
	if ctx.Err() != nil {
		return false
	}
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-timer.C:
		return true
	case <-ctx.Done():
		return false
	}
}

// slimBackoff is the retry delay of the slim loop.
func slimBackoff(retry int) time.Duration {
	return 2 * time.Second << min(max(retry-1, 0), 5)
}

// streamReply sends one request and retries temporary failures.
func (a *Agent) streamReply(ctx context.Context, request models.Request, events chan<- Event, purpose string, store SessionStore) (models.Reply, error) {
	call := &providerCall{
		a: a, ctx: ctx, events: events, store: store, purpose: purpose,
		id: a.nextRequest.Add(1), started: time.Now(),
	}
	hashed := protocol.Trace(protocol.TraceRequestBuild)
	prompt, schema := requestHashes(request)
	hashed()
	if err := emit(events, protocol.RequestStartedEvent{
		RequestID: call.id, Purpose: purpose, PromptSHA256: &prompt, ToolSchemaSHA256: &schema,
		Profile: a.profile, AgentBackend: a.agentBackend,
	}); err != nil {
		return models.Reply{}, err
	}
	// The slim loop has its own retries. Do not multiply the two budgets.
	retries := a.retries
	if purpose == "pi_main" || purpose == "pi_summary" {
		retries = 0
	}
	reply, err := call.withRetries(request, retries)
	var fatal *fatalError
	if errors.As(err, &fatal) {
		return reply, fatal.error
	}
	outcome := "completed"
	switch {
	case err == nil:
	case ctx.Err() != nil:
		outcome = "cancelled"
	default:
		outcome = "failed"
	}
	_ = emit(events, protocol.RequestFinishedEvent{
		RequestID: call.id, ElapsedMS: call.elapsed(), FirstResponseMS: call.firstResponse, Outcome: outcome,
	})
	return reply, err
}

// fatalError ends a request without its final event.
type fatalError struct{ error }

func (c *providerCall) withRetries(request models.Request, retries int) (models.Reply, error) {
	for {
		reply, err := c.once(request)
		failure, ok := modelError(err)
		retryable := ok && failure.CanRetry()
		cancelled := c.ctx.Err() != nil
		if err != nil && !cancelled {
			// Best effort. A journal failure must not hide the provider error.
			_ = record(c.store, map[string]any{
				"type": "provider_failure", "request_id": c.id, "purpose": c.purpose, "attempt": c.attempt + 1,
				"will_retry": retryable && c.attempt < retries, "elapsed_ms": c.elapsed(),
				"http_status": c.partial.status, "headers": c.headers(), "error": errorDiagnostic(err),
			})
		}
		if err == nil {
			c.prependKept(&reply)
		}
		if !retryable || cancelled {
			return reply, err
		}
		if c.attempt == retries {
			if failed := c.persistPartial(); failed != nil {
				return reply, &fatalError{failed}
			}
			return reply, &models.Error{Kind: models.RetryExhausted, Attempts: c.attempt + 1, Source: failure}
		}
		unfit, fatal := c.prepareRetry(failure, &request)
		if fatal != nil {
			return reply, &fatalError{fatal}
		}
		if unfit != nil {
			if failed := c.persistPartial(); failed != nil {
				return reply, &fatalError{failed}
			}
			return reply, unfit
		}
		if err := emit(c.events, protocol.RequestActivityEvent{Activity: protocol.Retrying}); err != nil {
			return reply, &fatalError{err}
		}
		if err := notice(c.events, fmt.Sprintf("Retrying request (%d/%d): %s", c.attempt+1, c.a.retries, retryReason(failure))); err != nil {
			return reply, &fatalError{err}
		}
		if !sleep(c.ctx, failure.RetryDelay(c.attempt)) {
			// Keep the partial reply only when an earlier attempt kept text.
			if c.keptText != "" || c.keptReasoning != "" {
				if err := c.persistPartial(); err != nil {
					return reply, &fatalError{err}
				}
			}
			return reply, models.ErrCancelled
		}
		c.attempt++
		if err := emit(c.events, protocol.RequestActivityEvent{Activity: protocol.WaitingForModel}); err != nil {
			return reply, &fatalError{err}
		}
	}
}

// prepareRetry changes the request for the next attempt and clears the failed
// partial reply. unfit is a request that no longer fits the budget.
func (c *providerCall) prepareRetry(failure *models.Error, request *models.Request) (unfit, fatal error) {
	if failure.Kind == models.IncompleteToolCall && !c.repairRequested {
		// No call of the failed reply ran. Ask for a complete call, and do not
		// repair JSON.
		request.Messages = append(slices.Clip(request.Messages), models.UserMessage(
			"The previous response contained invalid or incomplete JSON tool arguments. No tools from that response were executed. Reissue the needed calls with complete, valid JSON arguments. Use smaller calls if necessary. Do not repeat actions completed before that response."))
		if err := request.CheckBudget(c.a.provider.Model()); err != nil {
			return err, nil
		}
		c.repairRequested = true
	}
	if failure.Kind == models.StreamIdleTimeout {
		// Only confirmed text is added. Incomplete tool calls are dropped.
		messages := slices.Clip(request.Messages)
		if text := string(c.partial.text[len(c.keptText):]); text != "" {
			messages = append(messages, models.AssistantText(text))
		}
		request.Messages = append(messages, models.UserMessage(
			"The previous response was interrupted. Continue the interaction from where it stopped. Do not repeat completed actions."))
		if err := request.CheckBudget(c.a.provider.Model()); err != nil {
			return err, nil
		}
		c.keptText, c.keptReasoning = string(c.partial.text), string(c.partial.reasoning)
		fatal = notice(c.events, fmt.Sprintf("No response data for 2 minutes; continuing interaction (recovery %d/%d)", c.attempt+1, c.a.retries))
	} else {
		fatal = emit(c.events, protocol.ResponseDiscardedEvent{
			TextBytes:      uint(len(c.partial.text) - len(c.keptText)),
			ReasoningBytes: uint(len(c.partial.reasoning) - len(c.keptReasoning)),
		})
		c.partial = partialReply{text: []byte(c.keptText), reasoning: []byte(c.keptReasoning)}
	}
	c.partial.thinking, c.partial.status, c.partial.headers = false, nil, nil
	return nil, fatal
}

func addUsage(total *models.Usage, usage models.Usage) {
	add := func(x, y uint64) uint64 {
		sum, carry := bits.Add64(x, y, 0)
		if carry != 0 {
			return ^uint64(0)
		}
		return sum
	}
	total.InputTokens = add(total.InputTokens, usage.InputTokens)
	total.OutputTokens = add(total.OutputTokens, usage.OutputTokens)
	total.CacheReadTokens = add(total.CacheReadTokens, usage.CacheReadTokens)
	total.CacheWriteTokens = add(total.CacheWriteTokens, usage.CacheWriteTokens)
}

// recordReply saves the reasoning and the usage of one reply.
func (a *Agent) recordReply(reply models.Reply, purpose string, store SessionStore, events chan<- Event) error {
	if a.reasoningTrace.Load() && reply.Reasoning != "" {
		if err := record(store, map[string]any{"type": "reasoning", "purpose": purpose, "text": reply.Reasoning}); err != nil {
			return err
		}
	}
	compaction := purpose == "pi_summary"
	entry := map[string]any{"type": "usage", "usage": reply.Usage}
	if compaction {
		entry["source"] = "compaction"
	}
	if err := record(store, entry); err != nil {
		return err
	}
	if err := emit(events, usageEvent(reply.Usage)); err != nil {
		return err
	}
	if !compaction && a.context != nil {
		a.context.Observe(reply.Usage)
	}
	return nil
}

// completion is a reply with its continuations.
type completion struct {
	reply     models.Reply
	exhausted bool
	early     *earlyStarts // nil when no call started
}

// complete gets one reply. A text reply that stops at the output limit is
// continued. The continuation prompts are not saved.
func (a *Agent) complete(ctx context.Context, request models.Request, store SessionStore, events chan<- Event, continuations *int, purpose string) (completion, error) {
	info := a.provider.Model()
	var out completion
	var segments []string
	for {
		if ctx.Err() != nil {
			return out, cancelledError(ctx)
		}
		attempt, segmentPurpose := request, purpose
		if len(segments) > 0 {
			segmentPurpose = "continuation"
			attempt.Messages = append(slices.Clip(request.Messages),
				models.AssistantText(out.reply.Text), models.UserMessage(continuationPrompt))
			if attempt.CheckBudget(info) != nil {
				// Keep the partial answer, marked as truncated.
				out.exhausted = true
				break
			}
		}
		reply, err := a.streamReply(ctx, attempt, events, segmentPurpose, store)
		if err != nil {
			return out, err
		}
		var early *earlyStarts
		if !reply.Truncated {
			early = a.startEarly(ctx, reply.ToolCalls)
		}
		if err := a.recordReply(reply, segmentPurpose, store, events); err != nil {
			early.close()
			return out, err
		}
		addUsage(&out.reply.Usage, reply.Usage)
		out.reply.StopReason = reply.StopReason
		if len(reply.ToolCalls) > 0 || !reply.Truncated {
			// A reply with calls is never continued.
			out.reply.Text += reply.Text
			if len(segments) == 0 {
				out.reply.ProviderData, out.reply.Reasoning = reply.ProviderData, reply.Reasoning
			}
			if len(reply.ToolCalls) > 0 {
				out.reply.ToolCalls, out.reply.Truncated = reply.ToolCalls, reply.Truncated
				out.early = early
			}
			break
		}
		// Empty or repeated output ends the loop.
		if reply.Text == "" || slices.Contains(segments, reply.Text) {
			out.exhausted = true
			break
		}
		out.reply.Text += reply.Text
		segments = append(segments, reply.Text)
		if *continuations >= maxContinuations {
			out.exhausted = true
			break
		}
		if ctx.Err() != nil {
			return out, cancelledError(ctx)
		}
		*continuations++
	}
	out.reply.Truncated = out.exhausted || out.reply.Truncated
	return out, nil
}

// SideComplete is one reply beside the main turn. It has no tools and saves only
// its usage with the source label. The caller decides how to save the reply.
func (a *Agent) SideComplete(ctx context.Context, system string, history []models.Message, prompt string, store SessionStore, events chan<- Event, source string) (models.Reply, error) {
	var none models.Reply
	if prompt == "" || len(prompt) > 262_144 {
		return none, stopped("prompt must contain 1..262144 bytes")
	}
	if ctx.Err() != nil {
		return none, cancelledError(ctx)
	}
	info := a.Model()
	request := models.Request{
		System:          system,
		Messages:        append(slices.Clip(history), models.UserMessage(prompt)),
		Tools:           []models.ToolDefinition{},
		MaxOutputTokens: info.OutputTokens,
	}
	if err := request.CheckBudget(info); err != nil {
		return none, err
	}
	reply, err := a.streamReply(ctx, request, events, "side_complete", store)
	if err != nil {
		return none, err
	}
	// Without tool schemas a model can still write its call envelope as text.
	if len(reply.ToolCalls) > 0 || strings.Contains(reply.Text, "<|DSML|") || strings.Contains(reply.Text, "<\uff5cDSML\uff5c") {
		return none, stopped("side completion must not call tools")
	}
	if len(reply.Text) > maxSideReplyBytes {
		return none, stopped("side completion reply exceeds 1 MiB")
	}
	// No usage event: the cost does not belong to the visible turn.
	return reply, record(store, map[string]any{"type": "usage", "source": source, "usage": reply.Usage})
}
