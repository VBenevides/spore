package harness

import (
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestApprovalOffPromptPolicyMatrix(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, mode := range []policy.ApprovalMode{policy.ApprovalOff, policy.ApprovalLax, policy.ApprovalStrict} {
			for _, saved := range []bool{false, true} {
				config := promptFixture(t)
				config.AgentBackend.Preset = source
				if saved {
					must(t, WriteApprovalMode(config.StateDir, mode))
				} else {
					config.ApprovalPolicy = &mode
				}
				view := prompts(t, &config)
				for _, text := range []string{view.System, view.ChildSystem} {
					if strings.Count(text, "<approval-off>") != map[bool]int{true: 1, false: 0}[mode == policy.ApprovalOff] {
						t.Fatalf("source=%s mode=%s saved=%v", source, mode, saved)
					}
				}
				if mode == policy.ApprovalOff {
					for _, phrase := range []string{"routine questions", "missing credentials", "destructive ambiguity", "missing required target", "grants no extra authority", "PLAN, sandbox, path, network, billing", "Cancellation and later user instructions", "Stop when the task is complete or blocked"} {
						contains(t, view.System, true, phrase)
					}
				}
				config.ReadOnlyHost = true
				contains(t, prompts(t, &config).System, false, "<approval-off>")
			}
		}
	}
	for _, legacy := range []policy.PermissionMode{policy.PermissionPermissive, policy.PermissionYolo} {
		config := promptFixture(t)
		config.PermissionMode = &legacy
		contains(t, prompts(t, &config).System, true, "<approval-off>")
	}
}

func TestApprovalOffPromptLivePolicyAndSessionChanges(t *testing.T) {
	app := liveApp(t, func(c *Config) { mode := policy.ApprovalOff; c.ApprovalPolicy = &mode })
	check := func(want bool) {
		t.Helper()
		config := app.Config()
		contains(t, prompts(t, &config).System, want, "<approval-off>")
	}
	check(true)
	strict := "strict"
	must(t, app.SetApprovalPolicy(&strict))
	check(false)
	first := app.SessionID()
	on := true
	must(t, app.SetYolo(&on))
	check(true)
	must(t, app.SwitchSession(nil))
	check(false)
	must(t, app.SwitchSession(&first))
	check(true)
	off := false
	must(t, app.SetYolo(&off))
	check(false)
	config := app.Config()
	must(t, app.Close())
	// Resume without repeating the original launch override uses saved strict.
	config.ApprovalPolicy = nil
	reopened, err := OpenApplication(config, "", &first)
	must(t, err)
	defer checkTestClose(t, reopened)
	config = reopened.Config()
	contains(t, prompts(t, &config).System, false, "<approval-off>")
}

func TestApprovalOffPromptOverridesAndMixedSources(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		config := promptFixture(t)
		off := policy.ApprovalOff
		config.ApprovalPolicy = &off
		config.AgentBackend.SystemPrompt = &source
		config.Mode = policy.ModePlan
		for _, overridden := range []bool{false, true} {
			if overridden {
				must(t, os.WriteFile(SystemOverridePath(&config), []byte("CUSTOM BASE"), 0o600))
			}
			view := prompts(t, &config)
			for _, text := range []string{view.System, view.ChildSystem} {
				if strings.Count(text, "<approval-off>") != 1 {
					t.Fatal("missing or duplicate guidance")
				}
			}
			contains(t, view.System, true, "PLAN, sandbox, path, network, billing")
			if overridden {
				contains(t, view.System, true, "CUSTOM BASE")
			}
		}
	}
}

func TestApprovalOffScriptedBlockerRequests(t *testing.T) {
	for _, reason := range []string{"missing credentials", "destructive ambiguity", "missing required target"} {
		t.Run(reason, func(t *testing.T) {
			config := promptFixture(t)
			mode := policy.ApprovalOff
			config.ApprovalPolicy = &mode
			system, err := SystemPrompt(&config)
			must(t, err)
			provider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "Blocked: " + reason, StopReason: "stop"}}})
			runner, err := agent.New(provider, nil, &sandbox.FakeEnvironment{}, policy.NewToolPolicy(policy.ModeExec))
			must(t, err)
			_, store, err := CreateNamedSession(t.TempDir())
			must(t, err)
			defer checkTestClose(t, store)
			answer, err := runner.Run(t.Context(), &agent.Turn{System: system, Prompt: "Complete the task", Store: store}, make(chan agent.Event, 256))
			must(t, err)
			requests := provider.Requests()
			if answer != "Blocked: "+reason || len(requests) != 1 || !strings.Contains(requests[0].System, ApprovalOffGuidance) {
				t.Fatal(answer, len(requests))
			}
		})
	}
}
