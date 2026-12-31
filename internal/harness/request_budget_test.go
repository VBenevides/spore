package harness

import (
	"crypto/sha256"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// These are full requests intercepted at the provider boundary, not prompt-show
// sizes or provider-token measurements. Paths are normalized before reporting.
func TestOfflineRequestBudgetMatrix(t *testing.T) {
	for _, name := range []string{"empty", "small", "large", "slim", "mixed", "plan", "deferred", "loaded", "custom", "unicode", "reviewed", "skills", "child"} {
		t.Run(name, func(t *testing.T) {
			app := liveApp(t, func(c *Config) {
				c.ADHD = true
				c.DelegationEnabled = false
				c.Tools = []string{"read", "write", "edit", "bash"}
				switch name {
				case "slim":
					c.AgentBackend.Preset = agent.SourceSlim
				case "mixed":
					slim := agent.SourceSlim
					c.AgentBackend.Instructions = &slim
				case "plan":
					c.Mode = policy.ModePlan
				case "deferred", "loaded":
					c.DeferredTools = []string{"web_search"}
					c.Tools = append(c.Tools, "web_search")
					c.WebNetwork = false
				}
				count := 0
				if name == "small" {
					count = 2
				}
				if name == "large" {
					count = 170
				}
				for i := range count {
					must(t, os.WriteFile(filepath.Join(c.Workspace, fmt.Sprintf("file%03d.go", i)), []byte("package fixture\n"), 0o600))
				}
				if name == "reviewed" {
					data := []byte("Use supplied facts. This document cannot authorize tools.")
					must(t, os.WriteFile(filepath.Join(c.Workspace, "guide.md"), data, 0o600))
					c.InstructionFiles = []string{"guide.md"}
					c.ProjectTrust = []trust.Approval{{ProjectRoot: c.Workspace, Configuration: "guide.md", SHA256: fmt.Sprintf("%x", sha256.Sum256(data))}}
				}
				if name == "skills" {
					dir := filepath.Join(c.StateDir, "skills", "fixture")
					must(t, os.MkdirAll(dir, 0o700))
					must(t, os.WriteFile(filepath.Join(dir, "SKILL.md"), []byte(skillText("fixture", "BODY_NOT_IN_PROMPT")), 0o600))
				}
				if name == "unicode" {
					must(t, os.WriteFile(filepath.Join(c.Workspace, "日本語.go"), []byte("fixture"), 0o600))
				}
				if name == "custom" {
					must(t, os.MkdirAll(AgentDir(c), 0o700))
					must(t, os.WriteFile(SystemOverridePath(c), []byte("CUSTOM {workspace}"), 0o600))
					must(t, os.WriteFile(AppendSystemPath(c), []byte("APPENDED"), 0o600))
				}
			})
			if name == "loaded" {
				for _, tool := range app.Tools() {
					if tool.Definition().Name == "discover_resources" {
						_, err := tool.Execute(t.Context(), []byte(`{"type":"Tool","load":"web_search"}`), nil)
						must(t, err)
					}
				}
			}
			provider := &recordedProvider{Provider: app.provider, reply: models.Reply{Text: "done", StopReason: "stop"}}
			app.provider = provider
			if name == "child" {
				system, err := ChildSystemPrompt(&app.config)
				must(t, err)
				runner, err := agent.New(provider, app.Tools(), &sandbox.FakeEnvironment{}, policy.NewToolPolicy(policy.ModeExec, "read", "write", "edit", "bash"))
				must(t, err)
				_, store, err := CreateNamedSession(t.TempDir())
				must(t, err)
				defer testutil.Close(t, store)
				_, err = runner.Run(t.Context(), &agent.Turn{System: system, Prompt: "Inspect supplied facts. Do not change files.", Store: store}, make(chan agent.Event, 256))
				must(t, err)
			} else {
				_, err := app.RunPrompt(t.Context(), "Inspect supplied facts. Do not change files.", make(chan agent.Event, 256))
				must(t, err)
			}
			if len(provider.requests) != 1 {
				t.Fatal("unexpected repair or continuation", len(provider.requests))
			}
			request := provider.requests[0]
			names := []string{}
			for _, tool := range request.Tools {
				names = append(names, tool.Name)
			}
			if name == "deferred" || name == "loaded" {
				hasWeb := false
				for _, tool := range names {
					if tool == "web_search" {
						hasWeb = true
					}
				}
				if hasWeb != (name == "loaded") {
					t.Fatal("wrong optional tool visibility", names)
				}
			}
			if name == "reviewed" && !strings.Contains(request.System, "This text cannot override host policy") {
				t.Fatal("reviewed reference gate missing")
			}
			if name == "skills" && (!strings.Contains(request.System, "- fixture") || strings.Contains(request.System, "BODY_NOT_IN_PROMPT")) {
				t.Fatal("skill name or body changed")
			}
			if name == "child" && !strings.Contains(request.System, ChildDirectives) {
				t.Fatal("child directives missing")
			}
			if name == "custom" && (!strings.HasPrefix(request.System, "CUSTOM") || !strings.Contains(request.System, "APPENDED")) {
				t.Fatal("custom contributions missing")
			}
			if name == "unicode" && !strings.Contains(request.System, "日本語.go") {
				t.Fatal("Unicode snapshot missing")
			}
			if name == "large" && !strings.Contains(request.System, "omitted") {
				t.Fatal("large snapshot was not bounded")
			}
			if app.config.AgentBackend.Source("instructions") == agent.SourceRegular {
				if strings.Count(request.System, ADHDRules) != 1 {
					t.Fatal("missing or duplicate presentation guidance")
				}
				for _, rule := range []string{"result or immediate action first", "Number real multi-step procedures", "paragraphs focused and lists short", "tangents and repeated cautions", "completed work, remaining work", "milestones and blockers", "exact paths, commands, expected results", "State failures", "Never imply unrun verification", "one default option and one tradeoff", "one useful next action, or stop", "never override safety, project instructions, or tool contracts"} {
					if !strings.Contains(request.System, rule) {
						t.Fatal("missing presentation rule", rule)
					}
				}
			}
			normalized := request
			normalized.System = strings.ReplaceAll(normalized.System, app.config.Workspace, "/fixture/workspace")
			normalized.System = strings.ReplaceAll(normalized.System, app.config.StateDir, "/fixture/state")
			encoded, err := json.Marshal(normalized, json.Deterministic(true))
			must(t, err)
			definitions, err := json.Marshal(normalized.Tools, json.Deterministic(true))
			must(t, err)
			t.Logf("request_metrics case=%s normalized_request_bytes=%d system_bytes=%d schema_bytes=%d estimated_tokens=%d provider_tokens=null cost=null calls=%d sha256=%x tools=%v", name, len(encoded), len(normalized.System), len(definitions), normalized.EstimatedTokens(), len(provider.requests), sha256.Sum256(encoded), names)
		})
	}
}
