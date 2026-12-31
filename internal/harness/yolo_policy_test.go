package harness

import (
	"testing"

	"github.com/VBenevides/spore/internal/policy"
)

func TestSettingsPreserveSessionYolo(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	mode := "strict"
	if err := app.SetApprovalPolicy(&mode); err != nil {
		t.Fatal(err)
	}
	command := map[string]any{"command": "git clone https://github.com/huggingface/oppi.git .agent-work/references/harnesses/oppi"}
	assertGuard := func(want bool) {
		t.Helper()
		p := app.agent.Policy()
		if _, guarded := p.GuardDecision("bash", command); guarded != want {
			t.Fatalf("guarded = %v, want %v (YOLO = %v)", guarded, want, app.config.Yolo)
		}
		if !want && (p.PermissionMode() != policy.PermissionYolo || p.UniformApprovals()) {
			t.Fatalf("YOLO lost its explicit policy or enabled fallback approvals: %s", p.PermissionMode())
		}
	}
	assertGuard(true)
	on := true
	if err := app.SetYolo(&on); err != nil {
		t.Fatal(err)
	}
	assertGuard(false)
	apply(t, app, "compact_keep_recent_tokens", "1234")
	assertGuard(false)
	if err := app.SetMode("exec"); err != nil {
		t.Fatal(err)
	}
	assertGuard(false)
	on = false
	if err := app.SetYolo(&on); err != nil {
		t.Fatal(err)
	}
	assertGuard(true)
	if got := app.guard.ApprovalPolicy(); got != policy.ApprovalStrict {
		t.Fatalf("YOLO disabled: approval policy = %s, want strict", got)
	}
}

func TestYoloPolicyRetainsReadOnlyHostGuard(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	app.readOnlyHost = true
	config := app.config
	config.Yolo = true
	p := app.toolPolicyFor(&config, app.guard)
	if _, guarded := p.GuardDecision("bash", map[string]any{"command": "git clone https://github.com/huggingface/oppi.git"}); !guarded {
		t.Fatal("read-only host lost its guard")
	}
	on := true
	if err := app.SetYolo(&on); err == nil {
		t.Fatal("read-only host accepted YOLO")
	}
}
