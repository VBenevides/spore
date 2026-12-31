package agent

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
)

type normalizedFixtureTool struct {
	*testTool
	canonical jsontext.Value
	failure   error
}

func (t *normalizedFixtureTool) NormalizeArguments(jsontext.Value) (jsontext.Value, error) {
	return t.canonical, t.failure
}

func TestNormalizationPrecedesAdmissionAndExecution(t *testing.T) {
	tool := &normalizedFixtureTool{testTool: &testTool{name: "write", write: true}, canonical: jsontext.Value(`{"path":"file","content":""}`)}
	h := newHarness(t, nil, tool)
	gate := &onceGate{allowed: func(call models.ToolCall) bool { return string(call.Arguments) == string(tool.canonical) }}
	h.agent.SetApprovals(gate)
	c := command("alias", "write", `{"filename":"file","data":""}`)
	got, refused, err := h.agent.preflight(t.Context(), &c, h.agent.tools(), map[string]bool{}, h.turn, nil)
	if err != nil || refused != nil || got != tool || gate.asked != 1 || string(c.Arguments) != string(tool.canonical) {
		t.Fatal(err, refused, gate.asked, c)
	}
	tool.run = func(_ context.Context, raw string) (string, error) {
		if raw != string(tool.canonical) {
			t.Error("execution used noncanonical arguments")
		}
		return "ok", nil
	}
	if result := h.agent.runTool(t.Context(), got, c); result.err != nil || result.output != "ok" {
		t.Fatal(result)
	}
}

func TestNormalizationCannotBypassGuardOrAskOnInvalidInput(t *testing.T) {
	for _, invalid := range []bool{false, true} {
		t.Run(map[bool]string{false: "denied_command", true: "invalid_arguments"}[invalid], func(t *testing.T) {
			tool := &normalizedFixtureTool{testTool: &testTool{name: "bash", write: true}, canonical: jsontext.Value(`{"command":"curl https://example.com/package.tgz"}`)}
			if invalid {
				tool.failure = errors.New("conflicting aliases")
			}
			h := newHarness(t, nil, tool)
			guarded(t, h, policy.ApprovalOff)
			gate := &onceGate{allowed: always(true)}
			h.agent.SetApprovals(gate)
			c := command("alias", "bash", `{"cmd":"curl https://example.com/package.tgz"}`)
			_, refused, err := h.agent.preflight(t.Context(), &c, h.agent.tools(), map[string]bool{}, h.turn, nil)
			if err != nil || refused == nil || gate.asked != 0 || tool.calls.Load() != 0 {
				t.Fatal(err, refused, gate.asked)
			}
			if invalid && !strings.Contains(refused.reason, "conflicting aliases") {
				t.Fatal(refused)
			}
		})
	}
}

func TestEarlyNormalizationMatchesFinalAdmission(t *testing.T) {
	tool := &normalizedFixtureTool{testTool: &testTool{name: "read", parallel: true, soon: true}, canonical: jsontext.Value(`{"path":"file"}`)}
	h := newHarness(t, nil, tool)
	c := command("alias", "read", `{"file":"file"}`)
	early := h.agent.startEarly(t.Context(), []models.ToolCall{c})
	defer early.close()
	_, refused, err := h.agent.preflight(t.Context(), &c, h.agent.tools(), map[string]bool{}, h.turn, nil)
	if err != nil || refused != nil {
		t.Fatal(err, refused)
	}
	run := early.take(c)
	if run == nil {
		t.Fatal("canonical call did not match early run")
	}
	if result := <-run.done; result.err != nil || tool.calls.Load() != 1 {
		t.Fatal(result, tool.calls.Load())
	}
}
