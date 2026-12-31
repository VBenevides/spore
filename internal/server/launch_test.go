package server

import (
	"encoding/json/jsontext"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
)

func TestLaunchFlags(t *testing.T) {
	state := t.TempDir()
	load := func(args ...string) (*Launch, error) {
		launch, err := NewLaunch(append([]string{"--state-dir", state}, args...))
		return launch, err
	}
	launch, err := load("--plan", "--profile", "yolo", "--tools-profile", "minimal", "--no-delegate",
		"--interactive-resume", "--role", "smol=openai/x", "--resume", "abc", "--backend", "none")
	if err != nil {
		t.Fatal(err)
	}
	config, err := launch.Load()
	if err != nil {
		t.Fatal(err)
	}
	// Explicit flags beat the profile.
	if config.Mode != policy.ModePlan || config.DelegationEnabled || !config.AutoResume || config.Backend != "none" ||
		config.Roles["smol"].Model != "x" || *launch.Options.Resume != "abc" || len(config.Tools) == 0 {
		t.Fatalf("config: %+v", config)
	}
	for args, want := range map[string]string{
		"--nope 1":              "unknown option --nope",
		"--model":               "option requires a value",
		"--shell-env A_TOKEN=1": "looks like a credential",
		"--provider nope":       "provider must be",
		"--page x":              "--page must be",
		"extra value":           "unknown option extra",
	} {
		if _, err := NewLaunch(strings.Fields(args)); err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("%s: %v", args, err)
		}
	}
	goal, err := NewLaunch([]string{"goal", "add", "text", "--session", "s", "--tokens", "5"})
	if err != nil || !slices.Equal(goal.Options.Positionals, []string{"goal", "add", "text"}) || *goal.Options.Tokens != 5 {
		t.Fatal(goal, err)
	}
	fallback, _ := load("--backend", "none")
	if !fallback.ReadOnlyFallback(errors.New("secret-path scan exceeds 3 entries")) ||
		fallback.ReadOnlyFallback(errors.New("secret-path scan exceeds 3 entries")) {
		t.Fatal("fallback must apply once")
	}
	forced, err := fallback.Load()
	if err != nil || !forced.ReadOnlyHost || forced.Mode != policy.ModePlan {
		t.Fatal(forced.Mode, err)
	}
}

// Each flag must change the value that it names.
func TestLaunchEveryFlagTakesEffect(t *testing.T) {
	state := t.TempDir()
	config := func(args ...string) (harness.Config, MaintenanceOptions) {
		t.Helper()
		launch, err := NewLaunch(append([]string{"--state-dir", state}, args...))
		if err != nil {
			t.Fatal(args, err)
		}
		loaded, err := launch.Load()
		if err != nil {
			t.Fatal(args, err)
		}
		return loaded, launch.Options
	}
	for flags, check := range map[string]func(harness.Config, MaintenanceOptions) bool{
		"--exec":                   func(c harness.Config, _ MaintenanceOptions) bool { return c.Mode == policy.ModeExec },
		"--act":                    func(c harness.Config, _ MaintenanceOptions) bool { return c.Mode == policy.ModeExec },
		"--exec --ask":             func(c harness.Config, _ MaintenanceOptions) bool { return c.Mode == policy.ModePlan },
		"--delegate":               func(c harness.Config, _ MaintenanceOptions) bool { return c.DelegationEnabled },
		"--clean-env":              func(c harness.Config, _ MaintenanceOptions) bool { return c.CleanEnvironment },
		"--sandbox-ssh-agent":      func(c harness.Config, _ MaintenanceOptions) bool { return c.SandboxSSHAgent },
		"--no-sandbox-ssh-agent":   func(c harness.Config, _ MaintenanceOptions) bool { return !c.SandboxSSHAgent },
		"--auto-resume":            func(c harness.Config, _ MaintenanceOptions) bool { return c.AutoResume },
		"--no-auto-resume":         func(c harness.Config, _ MaintenanceOptions) bool { return !c.AutoResume },
		"--adhd":                   func(c harness.Config, _ MaintenanceOptions) bool { return c.ADHD },
		"--no-adhd":                func(c harness.Config, _ MaintenanceOptions) bool { return !c.ADHD },
		"--reasoning-trace":        func(c harness.Config, _ MaintenanceOptions) bool { return c.ReasoningTrace },
		"--no-reasoning-trace":     func(c harness.Config, _ MaintenanceOptions) bool { return !c.ReasoningTrace },
		"--advisor":                func(c harness.Config, _ MaintenanceOptions) bool { return c.Advisor.Enabled },
		"--no-advisor":             func(c harness.Config, _ MaintenanceOptions) bool { return !c.Advisor.Enabled },
		"--refresh":                func(_ harness.Config, o MaintenanceOptions) bool { return o.Refresh },
		"--expected-records 3":     func(_ harness.Config, o MaintenanceOptions) bool { return *o.Expected == 3 },
		"--page 0":                 func(_ harness.Config, o MaintenanceOptions) bool { return *o.Page == 1 },
		"--name n":                 func(_ harness.Config, o MaintenanceOptions) bool { return *o.Name == "n" },
		"--prompt-id 7":            func(_ harness.Config, o MaintenanceOptions) bool { return *o.PromptID == 7 },
		"--tool-call c":            func(_ harness.Config, o MaintenanceOptions) bool { return *o.ToolCall == "c" },
		"--decision not-run":       func(_ harness.Config, o MaintenanceOptions) bool { return *o.Decision == "not-run" },
		"--evidence e":             func(_ harness.Config, o MaintenanceOptions) bool { return *o.Evidence == "e" },
		"--select s":               func(_ harness.Config, o MaintenanceOptions) bool { return *o.Select == "s" },
		"--remove r":               func(_ harness.Config, o MaintenanceOptions) bool { return *o.Remove == "r" },
		"--method m":               func(_ harness.Config, o MaintenanceOptions) bool { return *o.Method == "m" },
		"--retries 4":              func(_ harness.Config, o MaintenanceOptions) bool { return *o.Retries == 4 },
		"--session s":              func(_ harness.Config, o MaintenanceOptions) bool { return *o.Session == "s" },
		"--provider openai":        func(c harness.Config, _ MaintenanceOptions) bool { return *c.Provider == models.OpenAI },
		"--model m":                func(c harness.Config, _ MaintenanceOptions) bool { return *c.Model == "m" },
		"--thinking-level high":    func(c harness.Config, _ MaintenanceOptions) bool { return *c.ReasoningEffort == models.EffortHigh },
		"--advisor-role smol":      func(c harness.Config, _ MaintenanceOptions) bool { return string(c.Advisor.Role) == "smol" },
		"--prewalk-into smol":      func(c harness.Config, _ MaintenanceOptions) bool { return string(c.PrewalkInto) == "smol" },
		"--container-image i":      func(c harness.Config, _ MaintenanceOptions) bool { return *c.ContainerImage == "i" },
		"--pi-sdk p":               func(c harness.Config, _ MaintenanceOptions) bool { return *c.AgentBackend.PiSDK == "p" },
		"--max-subagents 3":        func(c harness.Config, _ MaintenanceOptions) bool { return c.MaxSubagents == 3 },
		"--max-agents 2":           func(c harness.Config, _ MaintenanceOptions) bool { return c.MaxSubagents == 2 },
		"--shell-home /home/x":     func(c harness.Config, _ MaintenanceOptions) bool { return *c.ShellHome == "/home/x" },
		"--read-only /opt":         func(c harness.Config, _ MaintenanceOptions) bool { return slices.Contains(c.ReadOnlyRoots, "/opt") },
		"--approval-policy strict": func(c harness.Config, _ MaintenanceOptions) bool { return c.ApprovalPolicy != nil },
		"--permission-mode strict": func(c harness.Config, _ MaintenanceOptions) bool { return c.PermissionMode != nil },
		"--sandbox-scan-limit 9":   func(c harness.Config, _ MaintenanceOptions) bool { return c.SandboxScanLimit == 9 },
	} {
		if loaded, options := config(strings.Fields(flags)...); !check(loaded, options) {
			t.Error("no effect:", flags)
		}
	}
	// Each source flag selects its own component.
	for flag, selected := range map[string]func(agent.Composition) *agent.Source{
		"--system-prompt-source": func(b agent.Composition) *agent.Source { return b.SystemPrompt },
		"--instructions-source":  func(b agent.Composition) *agent.Source { return b.Instructions },
		"--tools-source":         func(b agent.Composition) *agent.Source { return b.Tools },
		"--tool-schemas-source":  func(b agent.Composition) *agent.Source { return b.ToolSchemas },
		"--tool-output-source":   func(b agent.Composition) *agent.Source { return b.ToolOutput },
		"--agent-loop-source":    func(b agent.Composition) *agent.Source { return b.AgentLoop },
		"--context-source":       func(b agent.Composition) *agent.Source { return b.Context },
		"--transport-source":     func(b agent.Composition) *agent.Source { return b.Transport },
	} {
		loaded, _ := config(flag, "spore-slim")
		if source := selected(loaded.AgentBackend); source == nil || *source != agent.SourceSlim {
			t.Error("no effect:", flag)
		}
	}
	if loaded, _ := config("--agent-backend", "spore-slim"); loaded.AgentBackend.Preset != agent.SourceSlim {
		t.Error("no effect: --agent-backend")
	}
	for _, flags := range []string{"--decision maybe", "--thinking-level huge", "--tools-profile x", "--approval-policy x",
		"--permission-mode x", "--shell-home relative", "--sandbox-scan-limit -1", "--agent-backend x", "--role smol", "--max-agents x"} {
		launch, err := NewLaunch(append([]string{"--state-dir", state}, strings.Fields(flags)...))
		if err == nil {
			_, err = launch.Load()
		}
		if err == nil {
			t.Error("accepted", flags)
		}
	}
}

func TestSavedValuesReplaceLaunchFlags(t *testing.T) {
	launch, err := NewLaunch([]string{"--state-dir", t.TempDir(), "--no-sandbox-ssh-agent", "--agent-backend", "spore-regular",
		"--tools-source", "spore-regular", "--backend", "none"})
	if err != nil {
		t.Fatal(err)
	}
	launch.Replace(map[string]jsontext.Value{"sandbox_ssh_agent": jsontext.Value("true"), "agent_backend": jsontext.Value(`"spore-slim"`)})
	config, err := launch.Load()
	if err != nil {
		t.Fatal(err)
	}
	if !config.SandboxSSHAgent || config.Backend != "none" || config.AgentBackend.Preset != agent.SourceSlim ||
		config.AgentBackend.Source("tools") != agent.SourceSlim {
		t.Fatal(config.SandboxSSHAgent, config.Backend, config.AgentBackend)
	}
}
