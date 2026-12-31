// The agent engine: the registry, the turn lifecycle and the request shape.

package agent

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Turn is the input and the output of one interaction. The agent changes
// History.
type Turn struct {
	System  string
	Prompt  string
	History []models.Message
	Store   SessionStore
	// Replay is optional. It reports that the caller runs the failed turn
	// again, so this run sends no final event.
	Replay func(error) bool
}

// toolConcurrency bounds the read-only calls of one agent that run together.
const toolConcurrency = 8

// registry is the state that an agent shares with its exec handles.
type registry struct {
	mu     sync.RWMutex
	tools  map[string]Tool
	policy policy.ToolPolicy
	hooks  []ToolHook
}

// toolSet is a copy of the registry for one loop.
type toolSet map[string]Tool

func (t toolSet) names() []string { return slices.Sorted(maps.Keys(t)) }

// Agent runs interactions with one provider.
type Agent struct {
	composition Composition
	provider    models.Provider
	shared      *registry
	// permits holds one value for each running concurrent or early call.
	permits     chan struct{}
	environment sandbox.Environment
	context     ContextPass // nil when there is no compaction
	approvals   ApprovalGate
	steering    *Steering

	imagesMu sync.Mutex
	images   []models.ImagePart // for the next user message

	nextRequest           atomic.Uint64
	retries               int
	reasoningTrace        atomic.Bool
	requestDiagnostics    atomic.Bool
	profile, agentBackend *string
}

// New returns an agent. Tool names must be nonempty and unique.
func New(provider models.Provider, tools []Tool, environment sandbox.Environment, toolPolicy policy.ToolPolicy) (*Agent, error) {
	list := map[string]Tool{}
	for _, tool := range tools {
		name := tool.Definition().Name
		if _, ok := list[name]; ok || name == "" {
			return nil, stopped(fmt.Sprintf("invalid or duplicate tool %q", name))
		}
		list[name] = tool
	}
	agent := &Agent{
		provider:    provider,
		shared:      &registry{tools: list, policy: toolPolicy},
		permits:     make(chan struct{}, toolConcurrency),
		environment: environment,
		steering:    &Steering{},
		retries:     2,
	}
	agent.reasoningTrace.Store(true)
	agent.requestDiagnostics.Store(true)
	return agent, nil
}

// ExecHandle is an independent command runner that shares the live policy,
// tools, hooks and sandbox. It shares no conversation state.
func (a *Agent) ExecHandle() *Agent {
	return &Agent{
		composition: a.composition, provider: a.provider, shared: a.shared, permits: a.permits,
		environment: a.environment, approvals: a.approvals, steering: &Steering{},
		retries: a.retries, profile: a.profile, agentBackend: a.agentBackend,
	}
}

// SetProcessQuota runs no more calls together than the process quota admits. A
// quota rejects an extra process, so a larger group would fail calls. Zero is
// no quota. Call it before the first interaction.
func (a *Agent) SetProcessQuota(maxProcesses uint32) {
	limit := toolConcurrency
	if maxProcesses > 0 {
		limit = int(min(maxProcesses, toolConcurrency))
	}
	a.permits = make(chan struct{}, limit)
}

// SetComposition selects the implementation of each part.
func (a *Agent) SetComposition(composition Composition) { a.composition = composition }

// SetRequestProfile adds the configured profile and backend names to the
// request events.
func (a *Agent) SetRequestProfile(profile, agentBackend *string) {
	a.profile, a.agentBackend = profile, agentBackend
}

// SetRetries sets the provider retries.
func (a *Agent) SetRetries(retries int) error {
	if retries < 0 || retries > 2 {
		return stopped("provider retries must be between 0 and 2")
	}
	a.retries = retries
	return nil
}

// AttachImages adds images to the next user message. The request validator
// enforces the limits.
func (a *Agent) AttachImages(images []models.ImagePart) {
	a.imagesMu.Lock()
	defer a.imagesMu.Unlock()
	a.images = slices.Clone(images)
}

// SetApprovals sets the approval gate. Nil removes it.
func (a *Agent) SetApprovals(approvals ApprovalGate) { a.approvals = approvals }

// Steering is the mailbox of the running turn.
func (a *Agent) Steering() *Steering { return a.steering }

// SetContext sets the context pass.
func (a *Agent) SetContext(pass ContextPass) { a.context = pass }

// SetProvider replaces the provider and its context pass between turns.
func (a *Agent) SetProvider(provider models.Provider, pass ContextPass) {
	a.provider, a.context = provider, pass
}

// Model is the metadata of the active route.
func (a *Agent) Model() models.ModelInfo { return a.provider.Model() }

// Policy is the live tool policy.
func (a *Agent) Policy() policy.ToolPolicy {
	a.shared.mu.RLock()
	defer a.shared.mu.RUnlock()
	return a.shared.policy
}

// SetPolicy replaces the live tool policy. The next call uses it, also in a
// turn that runs.
func (a *Agent) SetPolicy(toolPolicy policy.ToolPolicy) {
	a.shared.mu.Lock()
	defer a.shared.mu.Unlock()
	a.shared.policy = toolPolicy
}

func (a *Agent) tools() toolSet {
	a.shared.mu.RLock()
	defer a.shared.mu.RUnlock()
	return maps.Clone(a.shared.tools)
}

func (a *Agent) hooks() []ToolHook {
	a.shared.mu.RLock()
	defer a.shared.mu.RUnlock()
	return a.shared.hooks
}

// RegisteredTools are the names of the tools, without regard to the policy.
func (a *Agent) RegisteredTools() []string { return a.tools().names() }

// SetTool adds or replaces one tool between turns. Nil removes it.
func (a *Agent) SetTool(name string, tool Tool) {
	a.shared.mu.Lock()
	defer a.shared.mu.Unlock()
	if tool == nil {
		delete(a.shared.tools, name)
	} else {
		a.shared.tools[name] = tool
	}
}

// SetReasoningTrace selects the display and the journal records of reasoning.
// It does not change what the model is asked for.
func (a *Agent) SetReasoningTrace(enabled bool) { a.reasoningTrace.Store(enabled) }

// SetRequestDiagnostics selects the request size events.
func (a *Agent) SetRequestDiagnostics(enabled bool) { a.requestDiagnostics.Store(enabled) }

// ResetToolSession drops the session state of each tool.
func (a *Agent) ResetToolSession() {
	for _, tool := range a.tools() {
		if resetter, ok := tool.(SessionResetter); ok {
			resetter.ResetSession()
		}
	}
}

// SetHooks replaces the tool hooks. They run in this order.
func (a *Agent) SetHooks(hooks []ToolHook) {
	a.shared.mu.Lock()
	defer a.shared.mu.Unlock()
	a.shared.hooks = slices.Clone(hooks)
}

// emit delivers one event. A consumer that does not read for 5 seconds ends
// the turn.
func emit(events chan<- Event, event Event) error {
	select {
	case events <- event:
		return nil
	default:
	}
	timer := time.NewTimer(5 * time.Second)
	defer timer.Stop()
	select {
	case events <- event:
		return nil
	case <-timer.C:
		return stopped("event consumer stalled")
	}
}

// offer delivers an event only when the consumer has room.
func offer(events chan<- Event, event Event) {
	select {
	case events <- event:
	default:
	}
}

func notice(events chan<- Event, message string) error {
	return emit(events, protocol.NoticeEvent{Message: message})
}

func record(store SessionStore, members map[string]any) error {
	return appendValue(store, mustEncode(members))
}

func appendValue(store SessionStore, value jsontext.Value) error {
	if err := store.Append(value); err != nil {
		return &StorageError{err}
	}
	return nil
}

func modelError(err error) (*models.Error, bool) {
	var model *models.Error
	ok := errors.As(err, &model)
	return model, ok
}

func isContextLimit(err error) bool {
	model, ok := modelError(err)
	return ok && model.IsContextLimit()
}

// errorDiagnostic describes a failure for the journal, without secrets.
func errorDiagnostic(err error) any {
	var (
		final    *FinalizationError
		storage  *StorageError
		stop     *StoppedError
		recovery *ContextRecoveryError
	)
	switch {
	case errors.As(err, &final):
		var prior any
		if final.Prior != nil {
			prior = errorDiagnostic(final.Prior)
		}
		return map[string]any{"kind": "finalization", "prior": prior}
	case errors.As(err, &storage):
		kind := "Other"
		switch {
		case errors.Is(err, fs.ErrNotExist):
			kind = "NotFound"
		case errors.Is(err, fs.ErrPermission):
			kind = "PermissionDenied"
		}
		return map[string]any{"kind": "storage", "io_kind": kind}
	case errors.As(err, &stop):
		return map[string]any{"kind": "stopped", "message": stop.Reason}
	case errors.As(err, &recovery):
		return map[string]any{"kind": "context_recovery", "reason": recovery.Reason}
	case errors.Is(err, ErrIncompleteResponse):
		return map[string]any{"kind": "incomplete_response"}
	case errors.Is(err, ErrContextLimit):
		return map[string]any{"kind": "context_limit"}
	}
	if model, ok := modelError(err); ok {
		return model.Diagnostic()
	}
	return map[string]any{"kind": "execution", "message": err.Error()}
}

// isAdvertised selects the schemas of a mode. PLAN has the read-only tools,
// and write and edit for .agent-work/. EXEC has each exposed tool.
func isAdvertised(name string, tool Tool, toolPolicy policy.ToolPolicy) bool {
	return toolPolicy.Enabled(name) && exposed(tool) &&
		(toolPolicy.Mode() == policy.ModeExec || tool.ReadOnly() ||
			toolPolicy.PlanWrites() && (name == "write" || name == "edit"))
}

// toolPrompt is the <tools> section for the advertised schemas.
func toolPrompt(tools toolSet, toolPolicy policy.ToolPolicy) string {
	advertised := func(name string) bool {
		tool, ok := tools[name]
		return ok && isAdvertised(name, tool, toolPolicy)
	}
	var list []string
	for _, name := range tools.names() {
		if !advertised(name) {
			continue
		}
		// The schemas hold the descriptions. Repeat only the action selectors
		// and the discovery tool.
		var schema struct {
			Properties map[string]jsontext.Value `json:"properties"`
		}
		_ = json.Unmarshal(tools[name].Definition().Parameters, &schema)
		selectors := ""
		for _, field := range []string{"action", "operation"} {
			choices := members(schema.Properties[field])["enum"]
			if choices.Kind() == '[' {
				selectors += " " + field + "=" + string(mustEncode(choices))
			}
		}
		if selectors != "" || name == "discover_resources" {
			list = append(list, "- "+name+selectors)
		}
	}
	if toolPolicy.Mode() == policy.ModePlan && toolPolicy.PlanWrites() && (advertised("write") || advertised("edit")) {
		list = append(list, "PLAN mode: write and edit only files under .agent-work/.")
	}
	if len(list) == 0 {
		return ""
	}
	guidance := "Select actions with JSON arguments. A list action lists that tool's records."
	if advertised("discover_resources") {
		guidance += ` discover_resources {"type":"Tool","query":""} lists deferred tools (up to 20 results); narrow by name or substring. Load {"type":"Tool","load":"name"} before use. Use type=Resource to find and load skills, templates, and reference text. Supply exactly one non-null query or load. Discovery omits eager tools.`
	}
	return "<tools>\n" + guidance + "\n" + strings.Join(list, "\n") + "\n</tools>"
}

// interactionRequest is one request of a turn: the system prompt with the tool
// section, a copy of the history, and the output limit of the model.
func (a *Agent) interactionRequest(system string, history []models.Message, tools toolSet, toolPolicy policy.ToolPolicy) models.Request {
	if a.composition.Source("instructions") != SourceSlim {
		if section := toolPrompt(tools, toolPolicy); section != "" {
			system += "\n\n" + section
		}
	}
	definitions := []models.ToolDefinition{}
	for _, name := range tools.names() {
		if isAdvertised(name, tools[name], toolPolicy) {
			definitions = append(definitions, tools[name].Definition())
		}
	}
	if a.composition.Source("tool_schemas") == SourceSlim {
		order := func(tool models.ToolDefinition) int {
			if i := slices.Index([]string{"read", "bash", "edit", "write"}, tool.Name); i >= 0 {
				return i
			}
			return 4
		}
		slices.SortStableFunc(definitions, func(x, y models.ToolDefinition) int { return order(x) - order(y) })
	}
	return models.Request{
		System:          system,
		Messages:        slices.Clone(history),
		Tools:           definitions,
		MaxOutputTokens: a.provider.Model().OutputTokens,
	}
}

// CompactionIdentity identifies the current slim projection.
func (a *Agent) CompactionIdentity(system string) jsontext.Value {
	return a.requestIdentity(a.CompactedRequest(system, nil))
}

func (a *Agent) requestIdentity(request models.Request) jsontext.Value {
	model := a.Model()
	return mustEncode(map[string]any{
		"implementation": "rust-pi-v1", "composition": a.composition.Resolved(models.Version),
		"system": request.System, "tools": request.Tools, "model": model.ID,
		"context_window": model.ContextTokens, "output_tokens": model.OutputTokens, "retries": a.retries,
	})
}

// SlimContext is the active context of a slim session: the latest valid
// projection and the journal messages after it.
func (a *Agent) SlimContext(system string, history []models.Message, records []jsontext.Value) (SlimContext, error) {
	identity := a.CompactionIdentity(system)
	entries, count := sessionState(records, history, identity)
	view, _, err := restoreSlimView(entries, history, count)
	return SlimContext{Identity: identity, View: view}, err
}

// CompactedRequest is the request of a view on the active model.
func (a *Agent) CompactedRequest(system string, history []models.Message) models.Request {
	return a.interactionRequest(system, history, a.tools(), a.Policy())
}

// SlimCheckpointRecord is one durable slim projection of the history.
func (a *Agent) SlimCheckpointRecord(identity jsontext.Value, records []jsontext.Value, history, messages []models.Message) (jsontext.Value, error) {
	data := map[string]any{"entries": []any{map[string]any{"type": "compaction", "messages": messages}}}
	if entries, _ := sessionState(records, history, identity); len(entries) == 0 {
		data["header"] = map[string]any{"type": "session", "implementation": "rust-pi-v1"}
	}
	return sessionCheckpoint(mustEncode(data), history, identity)
}

// Run runs one interaction. It always sends a final turn_finished event.
func (a *Agent) Run(ctx context.Context, turn *Turn, events chan<- Event) (string, error) {
	started := time.Now()
	before := turn.Store.RecordCount()
	// A panic of a provider or a tool must release the mailbox, or the next
	// turn of the session cannot start.
	released := false
	defer func() {
		if !released {
			a.steering.Finish()
		}
	}()
	elapsed := func() uint64 { return uint64(time.Since(started).Milliseconds()) }
	// The records of a turn share one sync at its end. A tool that can change
	// state syncs before it starts.
	flush := func() error { return nil }
	if journal, ok := turn.Store.(syncGrouper); ok {
		flush = sync.OnceValue(journal.DeferSync())
		defer func() { _ = flush() }()
	}
	text, err := func() (string, error) {
		done := make(chan struct{})
		var ticker sync.WaitGroup
		defer ticker.Wait()
		defer close(done)
		ticker.Go(func() {
			tick := time.NewTicker(time.Second)
			defer tick.Stop()
			for {
				select {
				case <-tick.C:
					offer(events, protocol.TurnElapsedEvent{ElapsedMS: elapsed()})
				case <-done:
					return
				}
			}
		})
		return a.runInner(ctx, turn, events)
	}()
	released = true
	for _, id := range a.steering.Finish() {
		_ = emit(events, protocol.SteeringRejectedEvent{ID: id})
	}
	original := "completed"
	switch {
	case err == nil:
	case ctx.Err() != nil:
		original = "cancelled"
	default:
		original = "failed"
		// Best effort, before the record that closes the turn.
		_ = record(turn.Store, map[string]any{"type": "turn_failure", "error": errorDiagnostic(err), "display": err.Error()})
	}
	var promptID, elapsedMS *uint64
	records := turn.Store.Records()
	for i := before; i < len(records); i++ {
		if RecordKind(records[i]) == "message" && RecordRole(records[i]) == "user" {
			id := uint64(i) + 1
			promptID = &id
			break
		}
	}
	if promptID != nil {
		duration := elapsed()
		timing := map[string]any{"type": "interaction_timing", "prompt_id": *promptID, "elapsed_ms": duration, "status": original}
		if source := turn.Store.Append(mustEncode(timing)); source != nil {
			err = &FinalizationError{Source: source, Prior: err}
		} else {
			elapsedMS = &duration
		}
	}
	if source := flush(); source != nil {
		var final *FinalizationError
		if !errors.As(err, &final) {
			err, elapsedMS = &FinalizationError{Source: source, Prior: err}, nil
		}
	}
	finished := protocol.TurnFinishedEvent{Text: text, Status: "completed", PromptID: promptID, ElapsedMS: elapsedMS}
	if err != nil {
		var final *FinalizationError
		finished.Text, finished.Status = err.Error(), "failed"
		if ctx.Err() != nil && !errors.As(err, &final) {
			finished.Text, finished.Status = "", "cancelled"
		}
		text = ""
	}
	// The final event does not depend on the cancellation.
	if err == nil || turn.Replay == nil || !turn.Replay(err) {
		_ = emit(events, finished)
	}
	return text, err
}

func (a *Agent) runInner(ctx context.Context, turn *Turn, events chan<- Event) (text string, err error) {
	promptID, err := a.admitPrompt(turn, events)
	if err != nil {
		return "", err
	}
	// A summary job must not outlive the turn. A failed turn still records its
	// billed usage.
	var pending *BackgroundCompaction
	defer func() {
		switch {
		case pending == nil:
		case err != nil:
			_ = a.discardPending(&pending, turn, events)
		default:
			pending.Cancel()
		}
	}()
	if a.composition.Source("agent_loop") == SourceSlim {
		return a.runSlim(ctx, turn, events, promptID, &pending)
	}
	return a.runRegular(ctx, turn, events, promptID, &pending)
}

// admitPrompt validates and stores the user prompt. It returns its ID.
func (a *Agent) admitPrompt(turn *Turn, events chan<- Event) (uint64, error) {
	if turn.Prompt == "" || len(turn.Prompt) > 262_144 {
		return 0, stopped("prompt must contain 1..262144 bytes")
	}
	if err := emit(events, protocol.TurnStartedEvent{}); err != nil {
		return 0, err
	}
	user := models.UserMessage(turn.Prompt)
	a.imagesMu.Lock()
	user.Images, a.images = a.images, nil
	a.imagesMu.Unlock()
	// The resume list orders sessions by this time.
	if err := record(turn.Store, map[string]any{"type": "message", "at": max(time.Now().Unix(), 0), "message": user}); err != nil {
		return 0, err
	}
	turn.History = append(turn.History, user)
	id := uint64(turn.Store.RecordCount())
	return id, emit(events, promptSaved(turn.Store))
}

// pageCounter is a store that also counts pages without a user prompt, such as
// side conversations.
type pageCounter interface{ PageCount() int }

func promptSaved(store SessionStore) Event {
	records := store.Records()
	paged := false
	if len(records) > 0 {
		version, err := strconv.ParseUint(string(members(records[0])["page_context_version"]), 10, 64)
		paged = err == nil && version == 1
	}
	var total uint
	for _, entry := range records {
		paged = paged || recordType(entry) == "context_checkpoint"
		if RecordKind(entry) == "message" && RecordRole(entry) == "user" {
			total++
		}
	}
	// The new prompt is the last page.
	if counter, ok := store.(pageCounter); ok {
		total = uint(counter.PageCount())
	}
	event := PromptSavedEvent{PromptID: uint64(len(records)), Total: total}
	if paged {
		event.Archived = new(bool)
	}
	return event
}

func (a *Agent) emitSteering(promptID uint64, turn *Turn, events chan<- Event) error {
	applied, err := a.steering.apply(promptID, turn.Store, turn.History)
	if err != nil {
		return err
	}
	for _, input := range applied {
		if err := emit(events, protocol.SteeringAppliedEvent{ID: input.ID, Text: input.Text, PromptID: promptID}); err != nil {
			return err
		}
	}
	return nil
}
