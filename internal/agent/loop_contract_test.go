package agent

import (
	"context"
	"encoding/json/jsontext"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func command(id, name, arguments string) models.ToolCall {
	return models.ToolCall{ID: id, Name: name, Arguments: jsontext.Value(arguments)}
}

func bashRun(id, line string) models.Reply {
	return calls(command(id, "bash", `{"command":`+strconv.Quote(line)+`}`))
}

func eventsOf[T Event](events []Event) (out []T) {
	for _, event := range events {
		if typed, ok := event.(T); ok {
			out = append(out, typed)
		}
	}
	return out
}

// notExecuted checks the saved outcome of a call that never ran.
func notExecuted(t *testing.T, h *harness, id string) string {
	t.Helper()
	if slices.Contains(recordIDs(t, h, "tool_intent"), id) {
		t.Error("intent saved for", id)
	}
	for _, row := range journalRows(t, h, "tool_outcome") {
		if row["id"] != id {
			continue
		}
		message := row["message"].(map[string]any)
		text := message["text"].(string)
		if message["role"] != "tool" || message["tool_call_id"] != id || message["is_error"] != true {
			t.Error(message)
		}
		return text
	}
	t.Error("no outcome for", id)
	return ""
}

type onceGate struct {
	allowed func(models.ToolCall) bool
	asked   int
}

func (g *onceGate) Request(_ context.Context, call models.ToolCall, _ *policy.Ask, _ chan<- Event) (jsontext.Value, error) {
	g.asked++
	if !g.allowed(call) {
		return nil, &sandbox.Error{Kind: sandbox.KindDenied, Message: "fixture denied"}
	}
	return jsontext.Value(`{"decision":"allow_once","tool_id":"` + call.ID + `"}`), nil
}

func always(value bool) func(models.ToolCall) bool {
	return func(models.ToolCall) bool { return value }
}

func TestApprovalsAreAskedOnlyForEnabledToolsAndSavedBeforeIntent(t *testing.T) {
	for _, test := range []struct {
		enabled, allowed bool
		asked            int
		effects          int32
	}{{false, true, 0, 0}, {true, false, 1, 0}, {true, true, 1, 1}} {
		tool := &testTool{name: "count", write: true}
		h := newHarness(t, replies(calls(call("call-1", "count")), text("answer")), tool)
		if !test.enabled {
			h.agent.SetPolicy(policy.NewToolPolicy(policy.ModeExec))
		}
		gate := &onceGate{allowed: always(test.allowed)}
		h.agent.SetApprovals(gate)
		_, err := h.run(t.Context())
		if gate.asked != test.asked || tool.calls.Load() != test.effects || (err == nil) != (test.effects == 1) {
			t.Error(test, gate.asked, tool.calls.Load(), err)
		}
		if test.effects == 1 {
			kinds := h.kinds()
			if approval := slices.Index(kinds, "tool_approval"); approval < 0 || approval > slices.Index(kinds, "tool_intent") {
				t.Error(kinds)
			}
		}
	}
}

func guarded(t *testing.T, h *harness, mode policy.ApprovalMode) {
	t.Helper()
	guard, err := policy.NewGuard(policy.DefaultGuardPolicy())
	if err != nil {
		t.Fatal(err)
	}
	if mode != "" {
		guard.SetApprovalPolicy(mode)
	}
	h.agent.SetPolicy(policy.NewToolPolicy(policy.ModeExec, "bash").WithGuard(policy.PermissionGuarded, guard))
}

func TestGuardDeniedDownloadReturnsAToolErrorAndContinues(t *testing.T) {
	bash := &testTool{name: "bash", write: true}
	h := newHarness(t, replies(bashRun("download-1", "curl https://example.com/package.tgz"), text("finished without the download")), bash)
	guarded(t, h, policy.ApprovalOff)
	answer, err := h.run(t.Context())
	if err != nil || answer != "finished without the download" || bash.calls.Load() != 0 || len(h.provider.Requests()) != 2 {
		t.Fatal(answer, err)
	}
	const blocked = "download tools are blocked while approvals are off"
	if got := notExecuted(t, h, "download-1"); !strings.Contains(got, blocked) {
		t.Error(got)
	}
	if !slices.ContainsFunc(h.provider.Requests()[1].Messages, func(m models.Message) bool {
		return m.Role == "tool" && strings.Contains(m.Text, "download tools are blocked")
	}) {
		t.Error("the model does not see the refusal")
	}
}

func TestGuardRefusalsFailClosed(t *testing.T) {
	for _, test := range []struct {
		name, line string
		gate       bool
		wants      []string
	}{
		{"hard deny", "rm -rf /", false, []string{"approval required", "hard-denied command matched rule"}},
		{"denied approval", "rm -rf /", true, []string{"denied"}},
		{"ask without gate", "python script.py", false, []string{"approval required:"}},
	} {
		t.Run(test.name, func(t *testing.T) {
			bash := &testTool{name: "bash", write: true}
			h := newHarness(t, replies(bashRun("call-1", test.line)), bash)
			guarded(t, h, "")
			gate := &onceGate{allowed: always(false)}
			if test.gate {
				h.agent.SetApprovals(gate)
			}
			_, err := h.run(t.Context())
			if err == nil || bash.calls.Load() != 0 {
				t.Fatal(err)
			}
			for _, want := range test.wants {
				if !strings.Contains(err.Error(), want) {
					t.Error(err)
				}
			}
			if test.gate && gate.asked != 1 {
				t.Error(gate.asked)
			}
			if len(journalRows(t, h, "tool_approval")) != 0 || !strings.Contains(notExecuted(t, h, "call-1"), "tool call not executed") {
				t.Error(h.journal())
			}
		})
	}
}

func TestRequestAndToolTimings(t *testing.T) {
	h := newHarness(t, replies(calls(call("call-1", "count")), text("answer")), &testTool{name: "count", write: true})
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	started := eventsOf[protocol.RequestStartedEvent](h.events)
	finishes := eventsOf[protocol.RequestFinishedEvent](h.events)
	tools := eventsOf[protocol.ToolTimingEvent](h.events)
	if len(started) != 2 || count[protocol.RequestFirstResponseEvent](h.events) != 2 || len(finishes) != 2 || len(tools) != 1 || tools[0].Name != "count" {
		t.Fatal(len(started), len(finishes), tools)
	}
	for i, finish := range finishes {
		if started[i].Purpose != "main" || finish.Outcome != "completed" || finish.FirstResponseMS == nil || finish.ElapsedMS < *finish.FirstResponseMS {
			t.Errorf("%+v %+v", started[i], finish)
		}
	}
}

func TestAttachedImageEntersOneUserMessage(t *testing.T) {
	image, err := models.NewImagePart("image/png", []byte{0x89, 'P', 'N', 'G', 0x0d, 0x0a, 0x1a, 0x0a, 0}, new("shot.png"))
	if err != nil {
		t.Fatal(err)
	}
	h := newHarness(t, replies(text("seen"), text("again")))
	h.agent.AttachImages([]models.ImagePart{image})
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if first := h.turn.History[0].Images; len(first) != 1 || first[0].Digest() != image.Digest() {
		t.Fatal(first)
	}
	saved := journalRows(t, h, "message")[0]["message"].(map[string]any)["images"].([]any)
	if saved[0].(map[string]any)["media_type"] != "image/png" || len(h.provider.Requests()[0].Messages[0].Images) != 1 {
		t.Error(saved)
	}
	h.turn.Prompt = "again"
	if _, err := h.run(t.Context()); err != nil || len(h.turn.History[2].Images) != 0 {
		t.Error(err, h.turn.History)
	}
}

func TestPlanModeHidesActToolsAndKeepsTheSystemPrompt(t *testing.T) {
	for _, mode := range []policy.Mode{policy.ModeExec, policy.ModePlan} {
		h := newHarness(t, replies(text("answer")), &testTool{name: "count", write: true})
		h.agent.SetPolicy(policy.NewToolPolicy(mode, "count"))
		if _, err := h.run(t.Context()); err != nil {
			t.Fatal(err)
		}
		request := h.provider.Requests()[0]
		if request.System != "system" || (len(request.Tools) != 0) != (mode == policy.ModeExec) {
			t.Error(mode, request.System, request.Tools)
		}
	}
}

func TestNoHardStepBudget(t *testing.T) {
	var list []models.Reply
	for i := range 20 {
		list = append(list, calls(call("count-"+strconv.Itoa(i), "count")))
	}
	tool := &testTool{name: "count", write: true}
	h := newHarness(t, replies(append(list, text("answer"))...), tool)
	if answer, err := h.run(t.Context()); err != nil || answer != "answer" || tool.calls.Load() != 20 {
		t.Error(answer, err, tool.calls.Load())
	}
}

func output(value string, err error) func(context.Context, string) (string, error) {
	return func(context.Context, string) (string, error) { return value, err }
}

// The reminder is armed only by a complete passing check after the latest edit.
func TestChecksThatDoNotArmTheCompletionReminder(t *testing.T) {
	edit := func(id string) models.Reply { return calls(command(id, "edit", `{"path":"file"}`)) }
	passing := output("status: ok", nil)
	for _, test := range []struct {
		name         string
		first        []models.Reply
		follow       int
		bash         func(context.Context, string) (string, error)
		status, only string
	}{
		{"threshold not reached", []models.Reply{edit("e1"), bashRun("c1", "go test ./internal/agent")}, 0, passing, "", ""},
		{"failed check", []models.Reply{edit("e1"), bashRun("c1", "pytest -q")}, 9,
			output("", &sandbox.Error{Kind: sandbox.KindFailed, Message: "pytest failed"}), "", ""},
		{"check before any edit", []models.Reply{bashRun("b1", "pytest -q"), edit("e1")}, 9, passing, "", ""},
		{"later edit", []models.Reply{edit("e1"), bashRun("c1", "pytest -q"), edit("e2")}, 9, passing, "", ""},
		{"backend subset", []models.Reply{edit("e1"), bashRun("c1", "cargo test --backend bubblewrap")}, 9, passing, "passed", "backend:bubblewrap"},
		{"truncated result", []models.Reply{edit("e1"), bashRun("c1", "cargo test")}, 9,
			output("status: ok\n[tool result truncated]", nil), "incomplete", ""},
	} {
		t.Run(test.name, func(t *testing.T) {
			list := slices.Clone(test.first)
			for i := range test.follow {
				list = append(list, calls(call("follow-"+strconv.Itoa(i), "count")))
			}
			counter := &testTool{name: "count", write: true}
			h := newHarness(t, replies(append(list, text("answer"))...),
				&testTool{name: "edit", write: true}, &testTool{name: "bash", write: true, run: test.bash}, counter)
			answer, err := h.run(t.Context())
			if err != nil || answer != "answer" || counter.calls.Load() != int32(test.follow) || h.provider.AssertFinished() != nil {
				t.Fatal(answer, err)
			}
			for i, request := range h.provider.Requests() {
				if slices.ContainsFunc(request.Messages, func(m models.Message) bool { return m.Text == completionReminder }) {
					t.Error("reminded in request", i)
				}
			}
			if test.status != "" && !slices.ContainsFunc(eventsOf[protocol.VerificationEvidenceEvent](h.events), func(e protocol.VerificationEvidenceEvent) bool {
				return e.Status == test.status && !e.CoverageComplete && (test.only == "" || slices.Contains(e.Coverage, test.only))
			}) {
				t.Errorf("%+v", eventsOf[protocol.VerificationEvidenceEvent](h.events))
			}
		})
	}
}

func TestRepeatedCheckExposesPriorEvidenceAndStillRuns(t *testing.T) {
	bash := &testTool{name: "bash", write: true, run: output("status: ok", nil)}
	h := newHarness(t, replies(calls(call("e1", "edit")), bashRun("c1", "pytest -q"), bashRun("c2", "pytest -q"), text("answer")),
		&testTool{name: "edit", write: true}, bash)
	if _, err := h.run(t.Context()); err != nil || bash.calls.Load() != 2 {
		t.Fatal(err, bash.calls.Load())
	}
	var evidence []protocol.VerificationEvidenceEvent
	for _, event := range eventsOf[protocol.VerificationEvidenceEvent](h.events) {
		if event.Tool == "bash" {
			evidence = append(evidence, event)
		}
	}
	if len(evidence) != 2 {
		t.Fatal(evidence)
	}
	first, second := evidence[0], evidence[1]
	for _, event := range evidence {
		if event.Status != "passed" || !event.CoverageComplete || event.Applicability != "current" || event.StateSHA256 == nil || len(*event.StateSHA256) != 64 || len(event.CommandSHA256) != 64 {
			t.Errorf("%+v", event)
		}
	}
	if first.PriorApplicable || !second.PriorApplicable || second.PriorStatus == nil || *second.PriorStatus != "passed" ||
		first.CommandSHA256 != second.CommandSHA256 || *first.StateSHA256 != *second.StateSHA256 {
		t.Errorf("%+v %+v", first, second)
	}
}

// A cancelled or denied edit makes earlier evidence stale. No evidence event
// carries the arguments of the edit.
func TestUnfinishedMutationInvalidatesEvidence(t *testing.T) {
	const sentinel = "SECRET-SENTINEL-DO-NOT-COPY"
	for _, denied := range []bool{false, true} {
		edit := &testTool{name: "edit", write: true, run: output("", sandbox.ErrCancelled)}
		h := newHarness(t, replies(bashRun("c1", "pytest -q"), calls(command("edit-secret", "edit", `{"path":"secret.txt","new_text":"`+sentinel+`"}`))),
			&testTool{name: "bash", write: true, run: output("status: ok", nil)}, edit)
		ctx, cancel := context.WithCancel(t.Context())
		if denied {
			h.agent.SetApprovals(&onceGate{allowed: func(call models.ToolCall) bool { return call.Name != "edit" }})
		} else {
			edit.run = func(context.Context, string) (string, error) {
				cancel()
				return "", sandbox.ErrCancelled
			}
		}
		// Error paths offer evidence without blocking. Reserve room so this
		// assertion tests invalidation, not whether the receiver is scheduled.
		_, err := h.runWithEventCapacity(ctx, 32)
		cancel()
		if !denied && err == nil {
			t.Error("cancelled turn succeeded")
		}
		events := eventsOf[protocol.VerificationEvidenceEvent](h.events)
		if !slices.ContainsFunc(events, func(e protocol.VerificationEvidenceEvent) bool {
			return e.Tool == "bash" && e.Applicability == "stale" && e.InvalidatedBy != nil && *e.InvalidatedBy == "source"
		}) {
			t.Errorf("denied=%v %+v", denied, events)
		}
		if strings.Contains(string(mustEncode(events)), sentinel) {
			t.Error("evidence leaks arguments")
		}
	}
}

func TestReasoningTraceControlsJournalAndReplay(t *testing.T) {
	const thought = "private consideration"
	for _, traced := range []bool{true, false} {
		first := calls(call("call-1", "count"))
		first.Text = "answer"
		h := newHarness(t, []models.Step{{Reasoning: thought, Reply: first}, {Reply: text("done")}}, &testTool{name: "count", write: true})
		h.agent.SetReasoningTrace(traced)
		if answer, err := h.run(t.Context()); err != nil || answer != "done" {
			t.Fatal(answer, err)
		}
		var streamed string
		for _, event := range eventsOf[protocol.ReasoningDeltaEvent](h.events) {
			streamed += event.Text
		}
		rows := journalRows(t, h, "reasoning")
		saved := len(rows) == 1 && rows[0]["text"] == thought
		if saved != traced || (streamed == thought) != traced || strings.Contains(h.journal(), thought) != traced {
			t.Error(traced, streamed, h.journal())
		}
		next := h.provider.Requests()[1].Messages
		assistant := next[slices.IndexFunc(next, func(m models.Message) bool { return m.Role == "assistant" })]
		if strings.Contains(string(assistant.ProviderData), thought) != traced || strings.Contains(assistant.Text, thought) {
			t.Error(traced, string(assistant.ProviderData))
		}
		if !traced && assistant.ProviderData != nil {
			t.Error(string(assistant.ProviderData))
		}
	}
}
