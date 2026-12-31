package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// planned replays outcomes in order and records each request.
type planned struct {
	*models.Scripted
	info     models.ModelInfo
	outcomes []any // error or models.Reply
	requests []models.Request
}

func plan(outcomes ...any) *planned {
	return &planned{Scripted: models.NewScripted(nil), info: models.ScriptedModel(), outcomes: outcomes}
}

func (p *planned) Model() models.ModelInfo { return p.info }

func (p *planned) WithoutReasoning() models.Provider { return nil }

func (p *planned) Stream(ctx context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	if ctx.Err() != nil {
		return models.Reply{}, models.ErrCancelled
	}
	p.requests = append(p.requests, cloneRequestMessages(request))
	if len(p.outcomes) == 0 {
		return models.Reply{}, models.ProviderError("script exhausted")
	}
	next := p.outcomes[0]
	p.outcomes = p.outcomes[1:]
	if err, failed := next.(error); failed {
		return models.Reply{}, err
	}
	return next.(models.Reply), nil
}

func answered(text string, input, output uint64) models.Reply {
	return models.Reply{Text: text, Usage: models.Usage{InputTokens: input, OutputTokens: output}}
}

func oldInteraction() []models.Message {
	call := models.AssistantText("old assistant")
	call.ToolCalls = []models.ToolCall{{ID: "old-call", Name: "read", Arguments: jsontext.Value(`{"path":"old"}`)}}
	return []models.Message{models.UserMessage("Never delete user files."), call, models.ToolMessage("old-call", "old output", false)}
}

type recoveryRun struct {
	session *Session
	history []models.Message
	reply   string
	events  []agent.Event
}

// runRecovery runs "prompt" through an agent that uses the given context pass.
func runRecovery(t *testing.T, completion models.Provider, pass agent.ContextPass, history []models.Message, prompt string) (recoveryRun, error) {
	t.Helper()
	// The session has no header, so record identifiers match the Rust tests.
	session, err := CreateNewSession(filepath.Join(t.TempDir(), "recovery.jsonl"))
	must(t, err)
	t.Cleanup(func() { testutil.Close(t, session) })
	for _, message := range history {
		appendRecords(t, session, string(mustJSON(map[string]any{"type": "message", "message": message})))
	}
	backend, err := sandbox.SelectBackend("none")
	must(t, err)
	environment, err := backend.Create(t.Context(), sandbox.Profile{Workspace: t.TempDir(), AllowUnsandboxed: true})
	must(t, err)
	live, err := agent.New(completion, nil, environment, policy.NewToolPolicy(policy.ModeExec))
	must(t, err)
	live.SetContext(pass)
	must(t, live.SetRetries(0))
	saved, err := session.History()
	must(t, err)
	events := make(chan agent.Event, 512)
	turn := &agent.Turn{System: "fixture", Prompt: prompt, History: slices.Clone(saved), Store: session}
	reply, runErr := live.Run(t.Context(), turn, events)
	close(events)
	out := recoveryRun{session: session, reply: reply}
	for event := range events {
		out.events = append(out.events, event)
	}
	out.history, err = session.History()
	must(t, err)
	return out, runErr
}

func (r recoveryRun) records(kind string) []jsontext.Value {
	found := []jsontext.Value{}
	for _, record := range r.session.Records() {
		if agent.RecordKind(record) == kind {
			found = append(found, record)
		}
	}
	return found
}

func (r recoveryRun) compactionUsage() int {
	count := 0
	for _, record := range r.records("usage") {
		if strings.Contains(string(record), `"source":"compaction"`) {
			count++
		}
	}
	return count
}

func (r recoveryRun) finished(status, part string) bool {
	return slices.ContainsFunc(r.events, func(event agent.Event) bool {
		done, ok := event.(protocol.TurnFinishedEvent)
		return ok && done.Status == status && strings.Contains(done.Text, part)
	})
}

func TestContextLimitForcesOneCompactionAndOneRetry(t *testing.T) {
	completion := plan(models.ErrContextLimit, answered("recovered answer", 5, 2))
	summaries := plan(answered("Historical constraint: keep files.", 40, 20))
	out, err := runRecovery(t, completion, NewContextManager(summaries), oldInteraction(), "current task")
	if err != nil || out.reply != "recovered answer" || len(summaries.requests) != 1 || len(completion.requests) != 2 {
		t.Fatal(err, out.reply, len(summaries.requests), len(completion.requests))
	}
	retry := completion.requests[1]
	if len(retry.Messages) != 4 || retry.Messages[0].Role != "assistant" || !strings.Contains(retry.Messages[0].Text, "Historical constraint") ||
		retry.Messages[1].Text != "Never delete user files." || retry.Messages[2].Text != "current task" ||
		retry.Messages[3].Text != agent.RecoveryContinuationPrompt || retry.MaxOutputTokens != 4000 && retry.MaxOutputTokens != completion.info.OutputTokens {
		t.Fatal(string(mustJSON(retry)))
	}
	checkpoints := out.records("context_checkpoint")
	if len(checkpoints) != 1 {
		t.Fatal(len(checkpoints))
	}
	checkpoint := string(checkpoints[0])
	for _, part := range []string{`"through":1`, `"active_from":4`, "Historical constraint", `"context_tokens":`} {
		if !strings.Contains(checkpoint, part) {
			t.Fatal(part, checkpoint)
		}
	}
	records := out.session.Records()
	at := func(part string) int {
		return slices.IndexFunc(records, func(record jsontext.Value) bool { return strings.Contains(string(record), part) })
	}
	// The continuation is durable context after the checkpoint. It opens no page.
	if at(agent.RecoveryContinuationPrompt) <= at(`"context_checkpoint"`) {
		t.Fatal("continuation order")
	}
	pages := IndexPages(records)
	prompt := uint64(at(`"current task"`) + 1)
	if pages[len(pages)-1].PromptID != prompt {
		t.Fatal(pages, prompt)
	}
	if _, found, err := ElapsedMS(records, prompt); err != nil || !found {
		t.Fatal(found, err)
	}
	must(t, ValidateMetadata(records))
	if out.compactionUsage() != 1 || !out.finished("completed", "recovered answer") || len(out.history) != 5 || out.history[1].Text != "Never delete user files." ||
		!strings.Contains(out.history[0].Text, "Historical constraint") || out.history[2].Text != "current task" ||
		out.history[3].Text != agent.RecoveryContinuationPrompt || out.history[4].Text != "recovered answer" {
		t.Fatal(out.compactionUsage(), string(mustJSON(out.history)))
	}
	if !slices.ContainsFunc(out.events, func(event agent.Event) bool {
		size, ok := event.(protocol.ContextSizeEvent)
		return ok && strings.Contains(checkpoint, fmt.Sprintf(`"context_tokens":%d`, size.Tokens))
	}) {
		t.Fatal("no context size event", checkpoint)
	}
}

func TestContextLimitTerminalCases(t *testing.T) {
	check := func(name string, completion *planned, summaries *planned, history []models.Message, part string) recoveryRun {
		t.Helper()
		out, err := runRecovery(t, completion, NewContextManager(summaries), history, "current task")
		if err == nil || !strings.Contains(err.Error(), part) || !out.finished("failed", part) {
			t.Fatal(name, err)
		}
		return out
	}
	completion := plan(models.ErrContextLimit, models.ErrContextLimit, answered("never", 1, 1))
	summaries := plan(answered("summary", 4, 2))
	out := check("second", completion, summaries, oldInteraction(), "model context limit exceeded after one compaction retry")
	if len(completion.requests) != 2 || len(summaries.requests) != 1 || len(out.records("context_checkpoint")) != 1 || out.compactionUsage() != 1 ||
		len(completion.requests[1].Messages) != 4 {
		t.Fatal(len(completion.requests), len(summaries.requests))
	}

	completion = plan(models.ErrContextLimit)
	summaries = plan()
	check("nothing older", completion, summaries, nil, "no older interaction remains to compact")
	if len(completion.requests) != 1 || len(summaries.requests) != 0 {
		t.Fatal(len(completion.requests), len(summaries.requests))
	}

	completion = plan(models.ErrContextLimit)
	out = check("summary limit", completion, plan(models.ErrContextLimit, models.ErrContextLimit), oldInteraction(),
		"summary input still exceeds the model context limit after bounded recovery")
	if len(out.records("context_checkpoint")) != 0 {
		t.Fatal("checkpoint committed")
	}

	// A summary that stays truncated or empty is billed twice and then fails.
	truncated := models.Reply{Text: "partial", Truncated: true, Reasoning: "spent", Usage: models.Usage{OutputTokens: 9}}
	empty := models.Reply{Reasoning: "spent", Usage: models.Usage{OutputTokens: 9}}
	for name, bad := range map[string]models.Reply{"truncated": truncated, "empty": empty} {
		completion = plan(models.ErrContextLimit, answered("never", 1, 1))
		summaries = plan(bad, bad)
		out = check(name, completion, summaries, oldInteraction(), "forced summary could not be produced")
		if len(completion.requests) != 1 || len(summaries.requests) != 2 || out.compactionUsage() != 2 ||
			len(out.records("context_checkpoint")) != 0 || !strings.Contains(out.history[0].Text, "Never delete") {
			t.Fatal(name, len(summaries.requests), out.compactionUsage())
		}
	}
	_, _, err := NewContextManager(plan(truncated, truncated)).RecoverRequest(t.Context(), models.Request{System: "fixture", Tools: []models.ToolDefinition{},
		Messages: append(oldInteraction(), models.UserMessage("current task")), MaxOutputTokens: 4096})
	if err == nil || err.Error() != "invalid model request: invalid summary response: generation hit the model output limit" {
		t.Fatal(err)
	}

	// A wrapped limit recovers, and a long summary is accepted.
	long := strings.Repeat("Historical constraint. ", 450)
	completion = plan(&models.Error{Kind: models.RetryExhausted, Attempts: 3, Source: models.ErrContextLimit}, answered("wrapped", 3, 1))
	summaries = plan(answered(long, 11, 5))
	out, err = runRecovery(t, completion, NewContextManager(summaries), oldInteraction(), "current task")
	if err != nil || out.reply != "wrapped" || len(out.records("context_checkpoint")) != 1 || len(summaries.requests) != 1 ||
		!strings.Contains(completion.requests[1].Messages[0].Text, long) {
		t.Fatal(err, out.reply)
	}

	// An invalid section commits no checkpoint and keeps the history.
	history := oldInteraction()
	history[1].Text = strings.Repeat("large transcript ", 3000)
	provider := newLimitedProvider(8_000)
	provider.reply = func(string) string { return "" }
	out, err = runRecovery(t, plan(models.ErrContextLimit), NewContextManager(provider), history, "current task")
	if err == nil || len(out.records("context_checkpoint")) != 0 || out.compactionUsage() == 0 || out.history[1].Text != history[1].Text {
		t.Fatal(err, out.compactionUsage())
	}
}

// shrink replaces the older interactions with one fixed summary.
type shrink struct {
	agent.NoContext
	summary string
}

func (s shrink) Recover(_ context.Context, request models.Request, _ []jsontext.Value, _ chan<- agent.Event) (*models.Request, []models.Usage, error) {
	split := 0
	for index, message := range request.Messages {
		if message.Role == "user" {
			split = index
		}
	}
	request.Messages = append([]models.Message{models.AssistantText(s.summary)}, request.Messages[split:]...)
	return &request, nil, nil
}

func TestContextRetryOutputCapAndOversizedRetry(t *testing.T) {
	for _, test := range []struct{ window, output, want uint }{{32_768, 4096, 4096}, {1_048_576, 384_000, 32_768}} {
		completion := plan(models.ErrContextLimit, answered("capped", 1, 1))
		completion.info.ContextTokens, completion.info.OutputTokens = test.window, test.output
		if _, err := runRecovery(t, completion, shrink{summary: "Recovered summary."}, oldInteraction(), "current task"); err != nil {
			t.Fatal(err)
		}
		if first, second := completion.requests[0], completion.requests[1]; first.MaxOutputTokens != test.output ||
			second.MaxOutputTokens != test.want || second.Messages[len(second.Messages)-1].Text != agent.RecoveryContinuationPrompt {
			t.Fatal(first.MaxOutputTokens, second.MaxOutputTokens)
		}
	}
	// The provider decides about a recovered request that is still too large.
	completion := plan(models.ErrContextLimit, answered("oversized", 0, 0))
	prompt := strings.Repeat("x", 25_000)
	out, err := runRecovery(t, completion, shrink{summary: "Historical summary: " + strings.Repeat("s", 140_000)}, oldInteraction(), prompt)
	if err != nil || out.reply != "oversized" || len(completion.requests) != 2 {
		t.Fatal(err, out.reply)
	}
	retry := completion.requests[1]
	if len(retry.Messages) != 3 || retry.Messages[1].Text != prompt || retry.EstimatedTokens()+retry.MaxOutputTokens <= completion.info.ContextTokens ||
		!out.finished("completed", "oversized") {
		t.Fatal(len(retry.Messages), retry.EstimatedTokens())
	}
}

func TestCompactionDuringAndAfterATurn(t *testing.T) {
	// Pruning alone relieves the pressure.
	call := models.AssistantText("old assistant")
	call.ToolCalls = []models.ToolCall{{ID: "old-call", Name: "read", Arguments: jsontext.Value(`{"path":"old"}`)}}
	history := []models.Message{models.UserMessage("old task"), call, models.ToolMessage("old-call", strings.Repeat("x", 80_000), false), models.UserMessage("previous task")}
	for index := range 8 {
		history = append(history, models.UserMessage(fmt.Sprintf("filler %d", index)))
	}
	completion, summaries := plan(answered("answer", 0, 0)), plan()
	out, err := runRecovery(t, completion, NewContextManager(summaries), history, "current task")
	if err != nil || out.reply != "answer" || len(summaries.requests) != 0 || len(completion.requests) != 1 || len(out.records("context_checkpoint")) != 0 {
		t.Fatal(err, len(summaries.requests))
	}
	if sent := completion.requests[0]; sent.Messages[2].Role != "tool" || len(sent.Messages[2].Text) >= 1000 {
		t.Fatal(len(sent.Messages[2].Text))
	}

	// A turn that starts over the limit compacts while the request runs.
	prompt := strings.Repeat("p", 80_000)
	completion = plan(answered("started under the limit", 5, 1))
	completion.info.ContextTokens, completion.info.OutputTokens = 32_000, 4096
	summaries = plan(answered("never delete user files", 10, 2))
	summaries.info = completion.info
	out, err = runRecovery(t, completion, NewContextManager(summaries), oldInteraction(), prompt)
	if err != nil || out.reply != "started under the limit" || len(completion.requests) != 1 || len(summaries.requests) != 1 {
		t.Fatal(err, len(completion.requests), len(summaries.requests))
	}
	sent := completion.requests[0]
	if sent.Messages[len(sent.Messages)-1].Text != prompt || len(out.records("context_checkpoint")) != 1 || len(out.history) != 4 || out.history[1].Text != "Never delete user files." ||
		out.history[0].Role != "assistant" || !strings.Contains(out.history[0].Text, "never delete user files") ||
		out.history[2].Text != prompt || out.history[3].Text != "started under the limit" {
		t.Fatal(len(sent.Messages), len(out.history))
	}

	// A finished turn compacts before it reports completion.
	prompt, produced := strings.Repeat("p", 36_000), strings.Repeat("a", 30_000)
	completion = plan(answered(produced, 0, 0))
	completion.info.ContextTokens, completion.info.OutputTokens = 32_000, 4096
	summaries = plan(answered("never delete user files", 10, 2))
	summaries.info = completion.info
	out, err = runRecovery(t, completion, NewContextManager(summaries), oldInteraction(), prompt)
	if err != nil || out.reply != produced || len(completion.requests) != 1 || len(summaries.requests) != 1 || len(out.records("context_checkpoint")) != 1 {
		t.Fatal(err, len(summaries.requests), len(out.records("context_checkpoint")))
	}
	if checkpoint := string(out.records("context_checkpoint")[0]); !strings.Contains(checkpoint, `"through":1`) || !strings.Contains(checkpoint, `"active_from":4`) {
		t.Fatal(checkpoint)
	}
	done := slices.IndexFunc(out.events, func(e agent.Event) bool { _, ok := e.(protocol.TurnFinishedEvent); return ok })
	compacted := slices.IndexFunc(out.events, func(e agent.Event) bool { _, ok := e.(protocol.ContextCompactionEvent); return ok })
	if compacted < 0 || compacted > done || len(out.history) != 4 || out.history[1].Text != "Never delete user files." || out.history[3].Text != produced {
		t.Fatal(compacted, done, len(out.history))
	}
}

func staleHistory() models.Request {
	messages := []models.Message{models.UserMessage("Keep every user constraint.")}
	for index := range 12 {
		id := fmt.Sprintf("tool-%d", index)
		call := models.AssistantText("")
		call.ToolCalls = []models.ToolCall{{ID: id, Name: "bash", Arguments: jsontext.Value(`{"command":"test"}`)}}
		messages = append(messages, call, models.ToolMessage(id, "head "+strings.Repeat("stale-body-", 500)+" tail", false))
	}
	messages = append(messages, models.UserMessage("Current task stays verbatim."))
	return models.Request{System: "Current system instructions", Tools: []models.ToolDefinition{}, Messages: messages, MaxOutputTokens: 100}
}

func TestEveryCompactionPathUsesThePrunedView(t *testing.T) {
	chars := uint64(64)
	for _, mode := range []string{"manual", "automatic", "forced"} {
		provider := plan(answered("Keep every user constraint.", 10, 2))
		manager := NewContextManager(provider).WithStaleToolChars(&chars).WithCompactReserveTokens(0)
		request := staleHistory()
		view, err := manager.ModelView(request)
		must(t, err)
		split := len(request.Messages) - 1
		if view.Messages[2].Text == request.Messages[2].Text {
			t.Fatal("not pruned")
		}
		var usage []models.Usage
		var result models.Request
		switch mode {
		case "manual":
			manager.CompactNext()
			result, usage, err = manager.Prepare(t.Context(), request, nil, nil)
		case "automatic":
			manager.Observe(models.Usage{InputTokens: 120_000})
			result, usage, err = manager.Prepare(t.Context(), request, nil, nil)
		default:
			result, usage, err = manager.RecoverRequest(t.Context(), request)
		}
		original := staleHistory()
		if err != nil || len(usage) != 1 || len(provider.requests) != 1 || string(mustJSON(request)) != string(mustJSON(original)) ||
			result.Messages[len(result.Messages)-1].Text != original.Messages[split].Text {
			t.Fatal(mode, err, len(usage), len(provider.requests))
		}
		sent := provider.requests[0]
		if sent.System != original.System || string(mustJSON(sent.Messages[:split])) != string(mustJSON(view.Messages[:split])) ||
			!strings.Contains(sent.Messages[len(sent.Messages)-1].Text, "Summarize the following") || sent.Messages[0].Text != original.Messages[0].Text {
			t.Fatal(mode, len(sent.Messages))
		}
	}
	provider := plan(answered("summary", 10, 2))
	config := ContextPruneConfig{}
	manager := NewContextManager(provider).WithContextPrune(config)
	_, _, err := manager.RecoverRequest(t.Context(), staleHistory())
	must(t, err)
	original := staleHistory()
	split := len(original.Messages) - 1
	if string(mustJSON(provider.requests[0].Messages[:split])) != string(mustJSON(original.Messages[:split])) {
		t.Fatal("disabled pruning changed the summary input")
	}

	// A rejected summary uses one standalone request without replay data.
	replayed := staleHistory()
	replayed.Messages[1].ProviderData = jsontext.Value(`[{"type":"reasoning","encrypted_content":"ciphertext"}]`)
	provider = plan(models.ErrContextLimit, answered("recovered summary", 10, 2))
	result, usage, err := NewContextManager(provider).WithStaleToolChars(&chars).RecoverRequest(t.Context(), replayed)
	if err != nil || len(usage) != 1 || len(provider.requests) != 2 || !strings.Contains(result.Messages[0].Text, "recovered summary") {
		t.Fatal(err, len(usage), len(provider.requests))
	}
	first, fallback := provider.requests[0], provider.requests[1]
	if first.Messages[1].ProviderData == nil || len(fallback.Tools) != 0 || len(fallback.Messages) != 1 ||
		strings.Contains(fallback.Messages[0].Text, "ciphertext") || !strings.Contains(fallback.Messages[0].Text, "Keep every user constraint.") ||
		replayed.Messages[1].ProviderData == nil {
		t.Fatal(fallback.Messages[0].Text[:200])
	}
	// Persistent rejection is bounded.
	outcomes := make([]any, 70)
	for index := range outcomes {
		outcomes[index] = models.ErrContextLimit
	}
	provider = plan(outcomes...)
	_, usage, err = NewContextManager(provider).WithStaleToolChars(&chars).RecoverRequest(t.Context(), staleHistory())
	if !errors.Is(err, models.ErrContextLimit) || len(usage) != 0 || len(provider.requests) <= 2 || len(provider.requests) > 66 {
		t.Fatal(err, len(usage), len(provider.requests))
	}

	// Activity events bracket success and failure.
	for _, outcome := range []any{answered("summary", 10, 2), models.ErrContextLimit} {
		for _, manual := range []bool{true, false} {
			all := append([]any{outcome}, outcomes[:65]...)
			manager := NewContextManager(plan(all...)).WithCompactReserveTokens(0)
			events := make(chan agent.Event, 1024)
			if manual {
				manager.CompactNext()
				// Discarded on purpose: this case checks the events, also on failure.
				_, _, _ = manager.Prepare(t.Context(), staleHistory(), nil, events)
			} else {
				_, _, _ = manager.RecoverWithEvents(t.Context(), staleHistory(), events)
			}
			close(events)
			active, reports, seen := []bool{}, 0, []agent.Event{}
			for event := range events {
				seen = append(seen, event)
				switch value := event.(type) {
				case protocol.ContextCompactionEvent:
					active = append(active, value.Active)
				case protocol.CompactionReportEvent:
					reports++
				case protocol.NoticeEvent:
					t.Fatal("transcript notice", value.Message)
				}
			}
			_, failed := outcome.(error)
			if len(active) < 2 || !active[0] || active[len(active)-1] || (reports == 1) == failed {
				t.Fatal(manual, failed, active, reports, len(seen))
			}
		}
	}

	// A cancelled recovery calls no provider.
	cancelled, cancel := context.WithCancel(t.Context())
	cancel()
	provider = plan()
	request := staleHistory()
	_, usage, err = NewContextManager(provider).RecoverWithEvents(cancelled, request, nil)
	if !errors.Is(err, models.ErrCancelled) || len(usage) != 0 || len(provider.requests) != 0 ||
		string(mustJSON(request)) != string(mustJSON(staleHistory())) {
		t.Fatal(err, usage)
	}
}

func TestPendingSummaryIsVisibleAndStopsOnCancel(t *testing.T) {
	manager := NewContextManager(models.NewScripted([]models.Step{{DelayMS: 30_000}}))
	manager.CompactNext()
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	events := make(chan agent.Event, 16)
	done := make(chan error, 1)
	go func() {
		_, _, err := manager.Prepare(ctx, staleHistory(), nil, events)
		done <- err
	}()
	active := func() bool {
		for {
			select {
			case event := <-events:
				if value, ok := event.(protocol.ContextCompactionEvent); ok {
					return value.Active
				}
			case <-time.After(2 * time.Second):
				t.Fatal("no activity event")
			}
		}
	}
	if !active() {
		t.Fatal("not active")
	}
	select {
	case err := <-done:
		t.Fatal("ended early", err)
	default:
	}
	cancel()
	for active() {
	}
	if err := <-done; !errors.Is(err, models.ErrCancelled) {
		t.Fatal(err)
	}
}

func TestEvidenceReferencesSurviveCompactionAndRestart(t *testing.T) {
	chars := uint64(64)
	open := func(provider models.Provider) *ContextManager {
		return NewContextManager(provider).WithStaleToolChars(&chars).WithCompactReserveTokens(0)
	}
	provider := plan(answered("summary with evidence", 10, 2))
	request := staleHistory()
	view, err := open(provider).ModelView(request)
	must(t, err)
	split := len(request.Messages) - 1
	evidence := func(messages []models.Message) bool {
		return slices.ContainsFunc(messages, func(m models.Message) bool { return strings.Contains(m.Text, "evidence sha256:") })
	}
	recovered, usage, err := open(provider).RecoverRequest(t.Context(), request)
	if err != nil || len(usage) != 1 || len(provider.requests) != 1 || !evidence(view.Messages) || !evidence(provider.requests[0].Messages[:split]) ||
		recovered.Messages[len(recovered.Messages)-1].Text != request.Messages[split].Text ||
		string(mustJSON(provider.requests[0].Messages[:split])) != string(mustJSON(view.Messages[:split])) ||
		string(mustJSON(request)) != string(mustJSON(staleHistory())) {
		t.Fatal(err, len(usage), len(provider.requests))
	}
	restarted, err := open(plan()).ModelView(request)
	must(t, err)
	if string(mustJSON(restarted)) != string(mustJSON(view)) {
		t.Fatal("the view changed after a restart")
	}
}

func TestSummaryInputFollowsTheCurrentPrunedView(t *testing.T) {
	chars := uint64(64)
	// Saved tool bodies do not count once the view prunes them.
	provider := plan()
	provider.info.ContextTokens, provider.info.OutputTokens = 500_000, 128_000
	manager := NewContextManager(provider).WithStaleToolChars(&chars).WithCompactAfterTokens(200_000)
	request := staleHistory()
	request.Messages[2].Text = strings.Repeat("old tool output ", 60_000)
	view, err := manager.ModelView(request)
	must(t, err)
	events := make(chan agent.Event, 8)
	result, usage, err := manager.Prepare(t.Context(), request, nil, events)
	if err != nil || request.EstimatedTokens() <= 200_000 || view.EstimatedTokens() >= 200_000 || len(usage) != 0 ||
		len(provider.requests) != 0 || len(events) != 0 || string(mustJSON(result.Messages)) != string(mustJSON(request.Messages)) {
		t.Fatal(err, len(usage), len(provider.requests), len(events))
	}

	// A view that changed after a measurement is summarized as it is now.
	provider = plan(answered("new view", 10, 2))
	manager = NewContextManager(provider).WithStaleToolChars(&chars).WithCompactReserveTokens(0)
	request = staleHistory()
	manager.Observe(models.Usage{InputTokens: 22_000})
	call := models.AssistantText("")
	call.ToolCalls = []models.ToolCall{{ID: "new-call", Name: "bash", Arguments: jsontext.Value(`{"command":"test"}`)}}
	request.Messages = append(request.Messages, call, models.ToolMessage("new-call", "new output", false))
	split := len(request.Messages) - 3
	view, err = manager.ModelView(request)
	must(t, err)
	manager.CompactNext()
	result, usage, err = manager.Prepare(t.Context(), request, nil, nil)
	if err != nil || !strings.Contains(result.Messages[0].Text, "new view") || len(usage) != 1 || len(provider.requests) != 1 ||
		string(mustJSON(provider.requests[0].Messages[:split])) != string(mustJSON(view.Messages[:split])) {
		t.Fatal(err, len(usage), len(provider.requests))
	}

	// Replay data goes to the provider as data and never as summary text.
	replay := jsontext.Value(`[{"type":"reasoning","encrypted_content":"` + strings.Repeat("opaque-ciphertext-", 65_536) + `"}]`)
	old := models.AssistantText("Keep the configuration unchanged.")
	old.ProviderData = replay
	current := models.AssistantText("Current reasoning must still replay.")
	current.ProviderData = jsontext.Value(`{"spore_reasoning":"current private reasoning"}`)
	request = models.Request{System: "System instructions", Tools: []models.ToolDefinition{}, MaxOutputTokens: 100,
		Messages: []models.Message{models.UserMessage("User constraint."), old, models.UserMessage("Current task."), current}}
	original := string(mustJSON(request))
	provider = plan(answered("summary", 10, 2))
	manager = NewContextManager(provider).WithCompactReserveTokens(0)
	view, err = manager.ModelView(request)
	must(t, err)
	result, _, err = manager.RecoverRequest(t.Context(), request)
	if err != nil || string(mustJSON(view)) != original || string(mustJSON(request)) != original || len(provider.requests) != 1 ||
		len(result.Messages) != 4 || result.Messages[1].Text != "User constraint." ||
		string(mustJSON(result.Messages[2:])) != string(mustJSON(request.Messages[2:])) {
		t.Fatal(err, len(provider.requests), len(result.Messages))
	}
	sent := provider.requests[0].Messages
	if slices.ContainsFunc(sent, func(m models.Message) bool { return strings.Contains(m.Text, "opaque-ciphertext") }) ||
		string(sent[1].ProviderData) != string(replay) {
		t.Fatal("replay data in the summary text")
	}
}
