package agent

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type sessionReply struct {
	reply models.Reply
	err   error
}

type sessionLog struct {
	requests  []models.Request
	reasoning []bool
	replies   []sessionReply
}

// sessionProvider records each request and whether reasoning was on.
type sessionProvider struct {
	*models.Scripted
	log   *sessionLog
	plain bool
}

func (p sessionProvider) Model() models.ModelInfo {
	return models.ModelInfo{ID: "offline-session", ContextTokens: 100_000}
}

func (p sessionProvider) WithoutReasoning() models.Provider {
	p.plain = true
	return p
}

func (p sessionProvider) Stream(_ context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	var copied models.Request
	if err := json.Unmarshal(mustEncode(request), &copied); err != nil {
		return models.Reply{}, err
	}
	p.log.requests = append(p.log.requests, copied)
	p.log.reasoning = append(p.log.reasoning, !p.plain)
	if len(p.log.replies) == 0 {
		return models.Reply{}, models.InvalidError("unexpected provider request")
	}
	next := p.log.replies[0]
	p.log.replies = p.log.replies[1:]
	return next.reply, next.err
}

func done(value string) sessionReply    { return sessionReply{reply: text(value)} }
func failedWith(err error) sessionReply { return sessionReply{err: err} }

func sessionHarness(t *testing.T, context Source, tools []Tool, replies ...sessionReply) (*harness, *sessionLog) {
	t.Helper()
	h := newHarness(t, nil, tools...)
	log := &sessionLog{replies: replies}
	h.agent.provider = sessionProvider{Scripted: models.NewScripted(nil), log: log}
	h.agent.SetComposition(Composition{AgentLoop: new(SourceSlim), Context: new(context)})
	h.turn.System, h.turn.Prompt = "selected system", "current prompt"
	return h, log
}

func longHistory(pairs int) []models.Message {
	var history []models.Message
	for i := range pairs {
		history = append(history,
			models.UserMessage("old "+strconv.Itoa(i)+": "+strings.Repeat("x", 8000)),
			models.AssistantText("answer "+strconv.Itoa(i)+": "+strings.Repeat("y", 8000)))
	}
	return history
}

var pngHeader = []byte("\x89PNG\r\n\x1a\n")

func TestSlimSessionsKeepResponseItemsAndImages(t *testing.T) {
	for _, context := range []Source{SourceRegular, SourceSlim} {
		data := jsontext.Value(`[{"type":"reasoning","id":"reasoning-id","encrypted_content":"opaque-fixture"}]`)
		first := text("first")
		first.ProviderData = data
		h, log := sessionHarness(t, context, nil, sessionReply{reply: first}, done("second"))
		image, err := models.NewImagePart("image/png", pngHeader, nil)
		if err != nil {
			t.Fatal(err)
		}
		old := models.UserMessage("image history")
		old.Images = []models.ImagePart{image}
		h.turn.History = []models.Message{old}
		for _, want := range []string{"first", "second"} {
			if answer, err := h.run(t.Context()); err != nil || answer != want {
				t.Fatal(context, answer, err)
			}
		}
		if len(log.requests) != 2 || log.requests[1].Messages[0].Images[0].Digest() != image.Digest() ||
			!slices.ContainsFunc(log.requests[1].Messages, func(m models.Message) bool { return canonical(m.ProviderData) == canonical(data) }) {
			t.Error(context, log.requests)
		}
		if !strings.Contains(h.journal(), `"encrypted_content":"opaque-fixture"`) {
			t.Error(context, "provider data not saved")
		}
	}
}

func TestSlimInvalidImageFailsBeforeTheRequest(t *testing.T) {
	image, err := models.NewImagePart("image/png", pngHeader, nil)
	if err != nil {
		t.Fatal(err)
	}
	image.Data = "invalid"
	old := models.UserMessage("bad image")
	old.Images = []models.ImagePart{image}
	h, log := sessionHarness(t, SourceSlim, nil)
	h.turn.History = []models.Message{old}
	if _, err := h.run(t.Context()); err == nil || len(log.requests) != 0 {
		t.Error(err, len(log.requests))
	}
}

func runtimeEvents(t *testing.T, h *harness, kind string) (out []map[string]any) {
	t.Helper()
	for _, row := range journalRows(t, h, "pi_runtime") {
		if event := row["event"].(map[string]any); event["type"] == kind {
			out = append(out, event)
		}
	}
	return out
}

func TestSlimOwnsItsRetries(t *testing.T) {
	const secret = "do not log provider-controlled data"
	h, log := sessionHarness(t, SourceSlim, nil, failedWith(models.ProviderError(secret)), done("recovered"))
	if answer, err := h.run(t.Context()); err != nil || answer != "recovered" || len(log.requests) != 2 {
		t.Fatal(answer, err, len(log.requests))
	}
	if len(assistantRows(t, h)) != 1 || len(runtimeEvents(t, h, "auto_retry_start")) == 0 {
		t.Error(h.journal())
	}
	ends := runtimeEvents(t, h, "auto_retry_end")
	if len(ends) != 1 || ends[0]["success"] != true {
		t.Error(ends)
	}
	for _, kind := range []string{"pi_runtime", "pi_session"} {
		if strings.Contains(string(mustEncode(journalRows(t, h, kind))), "provider-controlled data") {
			t.Error("provider text saved in", kind)
		}
	}
	// The exhausted budget is not multiplied by host retries.
	temporary := failedWith(models.ProviderError("temporary failure"))
	h, log = sessionHarness(t, SourceSlim, nil, temporary, temporary, temporary)
	if _, err := h.run(t.Context()); err == nil || len(log.requests) != 3 {
		t.Error(err, len(log.requests))
	}
}

func TestSlimIncompleteToolCallIsNotRetried(t *testing.T) {
	h, log := sessionHarness(t, SourceSlim, nil, failedWith(&models.Error{Kind: models.IncompleteToolCall}))
	if _, err := h.run(t.Context()); err == nil || len(log.requests) != 1 || len(runtimeEvents(t, h, "auto_retry_start")) != 0 {
		t.Error(err, len(log.requests))
	}
}

func TestSlimCancellationStopsTheRetryBackoff(t *testing.T) {
	h, log := sessionHarness(t, SourceSlim, nil, failedWith(models.ProviderError("temporary failure")))
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	_, err := runWithEventHook(ctx, h, func(event Event) {
		if notice, ok := event.(protocol.NoticeEvent); ok && strings.Contains(notice.Message, "auto_retry_start") {
			cancel()
		}
	})
	if err == nil || len(log.requests) != 1 {
		t.Error(err, len(log.requests))
	}
}

func sessionSnapshots(t *testing.T, h *harness) (headers int, compacted bool) {
	t.Helper()
	for _, row := range journalRows(t, h, "pi_session") {
		data := row["data"].(map[string]any)
		if _, ok := data["header"]; ok {
			headers++
		}
		entries, _ := data["entries"].([]any)
		for _, entry := range entries {
			compacted = compacted || entry.(map[string]any)["type"] == "compaction"
		}
	}
	return headers, compacted
}

func TestSlimCompactedProjectionSurvivesARestart(t *testing.T) {
	const marker = "SDK SUMMARY MARKER"
	h, log := sessionHarness(t, SourceSlim, nil, failedWith(models.ErrContextLimit), done(marker), done("after compaction"), done("after restart"))
	h.turn.History = longHistory(6)
	original := slices.Clone(h.turn.History)
	hasMarker := func(request models.Request) bool {
		return slices.ContainsFunc(request.Messages, func(m models.Message) bool { return strings.Contains(m.Text, marker) })
	}
	if answer, err := h.run(t.Context()); err != nil || answer != "after compaction" {
		t.Fatal(answer, err)
	}
	if !sameMessages(h.turn.History[:len(original)], original) {
		t.Error("compaction rewrote the host history")
	}
	if len(log.requests) != 3 || len(log.requests[1].Tools) != 0 || log.reasoning[1] || !log.reasoning[0] || !log.reasoning[2] || !hasMarker(log.requests[2]) {
		t.Fatal(len(log.requests), log.reasoning)
	}
	before, compacted := sessionSnapshots(t, h)
	if !compacted {
		t.Fatal(h.kinds())
	}
	// A new agent over the same journal restores the projection.
	restarted, err := New(h.agent.provider, nil, h.agent.environment, h.agent.Policy())
	if err != nil {
		t.Fatal(err)
	}
	restarted.SetComposition(h.agent.composition)
	h.agent = restarted
	if answer, err := h.run(t.Context()); err != nil || answer != "after restart" {
		t.Fatal(answer, err)
	}
	after, _ := sessionSnapshots(t, h)
	if after != before || len(log.requests) != 4 || !hasMarker(log.requests[3]) || log.requests[3].System != "selected system" {
		t.Error(before, after, len(log.requests))
	}
}

func TestSlimFailedSummaryCommitsNoProjection(t *testing.T) {
	tooled := text("tool")
	tooled.ToolCalls = []models.ToolCall{call("summary_tool", "read")}
	for name, reply := range map[string]models.Reply{
		"empty":     {},
		"truncated": {Text: "partial", Truncated: true},
		"length":    {Text: "partial", StopReason: "length"},
		"blank":     {Text: " "},
		"tool":      tooled,
	} {
		retries := 0
		if len(reply.ToolCalls) == 0 {
			retries = 1
		}
		list := []sessionReply{failedWith(models.ErrContextLimit), {reply: reply}}
		for range retries {
			list = append(list, sessionReply{reply: reply})
		}
		h, log := sessionHarness(t, SourceSlim, nil, list...)
		h.turn.History = longHistory(6)
		original := slices.Clone(h.turn.History)
		_, err := h.run(t.Context())
		if err == nil || !sameMessages(h.turn.History[:len(original)], original) || len(log.requests) != 2+retries || len(journalRows(t, h, "pi_session")) != 0 {
			t.Error(name, err, len(log.requests))
		}
	}
}

func TestSlimLoopRunsHostToolsOnce(t *testing.T) {
	tool := &testTool{name: "read", run: func(_ context.Context, arguments string) (string, error) { return arguments, nil }}
	first := calls(
		command("one", "read", `{"zero":0,"false":false,"empty":"","missing":null}`),
		command("two", "read", `{"unicode":"🦀"}`))
	h, log := sessionHarness(t, SourceRegular, []Tool{tool}, sessionReply{reply: first}, done("done"))
	if _, err := h.run(t.Context()); err != nil || tool.calls.Load() != 2 || len(log.requests) != 2 {
		t.Fatal(err, tool.calls.Load())
	}
	results := h.outputs()
	if len(results) != 2 || !strings.Contains(results[0], `"false":false`) ||
		!slices.ContainsFunc(log.requests[1].Messages, func(m models.Message) bool { return m.ToolCallID != nil && *m.ToolCallID == "two" }) {
		t.Error(results)
	}
}

func TestSlimRefusesUnknownDuplicateAndReusedCalls(t *testing.T) {
	tool := &testTool{name: "read"}
	h, log := sessionHarness(t, SourceRegular, []Tool{tool}, sessionReply{reply: calls(call("bad", "missing"))}, done("done"))
	if _, err := h.run(t.Context()); err != nil || tool.calls.Load() != 0 ||
		!slices.ContainsFunc(log.requests[1].Messages, func(m models.Message) bool { return m.Role == "tool" && m.IsError }) {
		t.Error(err, tool.calls.Load())
	}
	for _, test := range []struct {
		ids    []string
		reused bool
	}{{[]string{"one", "one"}, false}, {[]string{""}, false}, {[]string{"used"}, true}} {
		var list []models.ToolCall
		for _, id := range test.ids {
			list = append(list, call(id, "read"))
		}
		tool := &testTool{name: "read"}
		h, _ := sessionHarness(t, SourceRegular, []Tool{tool}, sessionReply{reply: calls(list...)}, done("done"))
		if test.reused {
			previous := models.AssistantText("")
			previous.ToolCalls = []models.ToolCall{call("used", "read")}
			h.turn.History = []models.Message{models.UserMessage("previous"), previous, models.ToolMessage("used", "done", false)}
		}
		if _, err := h.run(t.Context()); err == nil || tool.calls.Load() != 0 {
			t.Error(test.ids, err, tool.calls.Load())
		}
	}
}

func TestSlimIncompleteHistoryFailsBeforeARequest(t *testing.T) {
	h, log := sessionHarness(t, SourceSlim, nil)
	h.turn.History = []models.Message{models.ToolMessage("orphan", "result", false)}
	_, err := h.run(t.Context())
	if err == nil || !strings.Contains(err.Error(), "invalid Spore context history") || len(log.requests) != 0 {
		t.Error(err, len(log.requests))
	}
}

func TestInvalidSlimProjectionFallsBackToHistory(t *testing.T) {
	orphan := models.AssistantText("")
	orphan.ToolCalls = []models.ToolCall{call("missing", "read")}
	for _, messages := range []any{"not-an-array", []models.Message{orphan}} {
		h, log := sessionHarness(t, SourceSlim, nil, done("answer"))
		h.turn.History = []models.Message{models.UserMessage("old"), models.AssistantText("old answer")}
		raw := append(slices.Clone(h.turn.History), models.UserMessage("current prompt"))
		h.store.records = []jsontext.Value{mustEncode(map[string]any{
			"type":           "pi_session",
			"identity":       h.agent.CompactionIdentity(h.turn.System),
			"history_count":  len(raw),
			"history_sha256": historyHash(raw),
			"data": map[string]any{
				"header":  map[string]any{"type": "session", "implementation": "rust-pi-v1"},
				"entries": []any{map[string]any{"type": "compaction", "messages": messages}},
			},
		})}
		answer, err := h.run(t.Context())
		if err != nil || answer != "answer" || len(log.requests) != 1 {
			t.Fatal(answer, err, len(log.requests))
		}
		notice := slices.IndexFunc(h.events, func(event Event) bool {
			n, ok := event.(protocol.NoticeEvent)
			return ok && strings.Contains(n.Message, "Invalid Spore context projection")
		})
		if notice < 0 || notice >= len(h.events)-1 {
			t.Error("no notice before the final event")
		}
		if !slices.ContainsFunc(log.requests[0].Messages, func(m models.Message) bool { return m.Text == "old answer" }) ||
			len(journalRows(t, h, "pi_session")) != 1 {
			t.Error(h.journal())
		}
	}
}

// canonical ignores the member order of a JSON value.
func canonical(value jsontext.Value) string {
	value = value.Clone()
	_ = value.Canonicalize()
	return string(value)
}

func TestSlimMetadataFormatterAndEmptyLoop(t *testing.T) {
	var metadata struct {
		Version  string            `json:"version"`
		Tools    []any             `json:"tools"`
		Source   string            `json:"source_sha256"`
		Sections map[string]string `json:"sections"`
	}
	if err := json.Unmarshal(PiAssets("/work", []string{"read", "bash", "edit", "write"}), &metadata); err != nil {
		t.Fatal(err)
	}
	if metadata.Version != "1.10.0" || len(metadata.Tools) != 4 || len(metadata.Source) != 64 || metadata.Sections["preamble"] == "" {
		t.Error(metadata.Version, len(metadata.Tools), metadata.Source)
	}
	if got, truncated := PiTruncate("zero\nfalse\n", false); got != "zero\nfalse\n" || truncated {
		t.Errorf("%q %v", got, truncated)
	}
	small := []models.Message{models.UserMessage("small")}
	if ShouldCompact(small, 100000, 1000) || PrepareCompaction(small, 1000, 0, 1000) != nil {
		t.Error("a small history needs no compaction")
	}
	h, log := sessionHarness(t, SourceRegular, []Tool{&testTool{name: "read"}}, done("done"))
	if _, err := h.run(t.Context()); err != nil || len(log.requests) != 1 || len(h.outputs()) != 0 || h.turn.History[len(h.turn.History)-1].Text != "done" {
		t.Error(err, len(log.requests))
	}
}
