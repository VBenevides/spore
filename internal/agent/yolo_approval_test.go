package agent

import (
	"testing"

	"github.com/VBenevides/spore/internal/policy"
)

func TestExplicitYoloDoesNotAskFallbackApproval(t *testing.T) {
	bash := &testTool{name: "bash", write: true}
	h := newHarness(t, replies(bashRun("clone-yolo", "git clone https://github.com/huggingface/oppi.git .agent-work/references/harnesses/oppi"), text("done")), bash)
	gate := &onceGate{allowed: always(false)}
	h.agent.SetApprovals(gate)
	h.agent.SetPolicy(policy.NewToolPolicy(policy.ModeExec, "bash").WithGuard(policy.PermissionYolo, nil))
	answer, err := h.run(t.Context())
	if err != nil || answer != "done" || gate.asked != 0 || bash.calls.Load() != 1 {
		t.Fatalf("answer=%q err=%v approvals=%d executions=%d", answer, err, gate.asked, bash.calls.Load())
	}
}
