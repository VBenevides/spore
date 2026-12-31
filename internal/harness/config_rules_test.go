package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

func loadText(t *testing.T, text string) (Config, error) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "config.yml")
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	return LoadConfig(path)
}

func mustLoad(t *testing.T, text string) Config {
	t.Helper()
	config, err := loadText(t, text)
	if err != nil {
		t.Fatal(text, err)
	}
	return config
}

func TestConfigBounds(t *testing.T) {
	config := mustLoad(t, `{}`)
	if config.Backend != "bubblewrap" || config.Mode != policy.ModeExec || config.DelegationEnabled || config.ADHD ||
		config.ProviderRetries != 2 || !config.SandboxNetwork || !config.WebNetwork || !config.ProviderRotation ||
		config.CompactReserveTokens != 16_384 || config.CompactThresholdPct != 80 || config.CompactAfterTokens != 0 ||
		!config.ContextPrune.Enabled || config.ContextPrune.MaxChars != 4_096 || config.StaleToolChars != nil {
		t.Fatalf("defaults: %+v", config)
	}
	if !slices.Equal(config.Tools, protocol.DefaultTools) {
		t.Fatal("default tools", config.Tools)
	}
	for _, text := range []string{
		`{"compact_reserve_tokens":1000000}`, `{"context_prune":{"max_chars":512}}`, `{"tools":["read","ast_search"]}`,
		`{"provider_retries":2}`, `{"adhd":true}`, `{"fallback":"claude/claude-sonnet-4-6"}`,
		`{"permissions":{"bash_allow":["["]}}`,
	} {
		config := mustLoad(t, text)
		if err := config.Validate(); err != nil {
			t.Error(text, err)
		}
	}
	for _, text := range []string{
		`{"compact_reserve_tokens":1000001}`, `{"compact_threshold_percent":0}`, `{"compact_threshold_percent":101}`,
		`{"compact_after_tokens":1000001}`, `{"context_prune":{"max_chars":255}}`, `{"context_prune":{"max_chars":16385}}`,
		`{"tools":["read","read"]}`, `{"tools":["service"]}`, `{"provider_retries":3}`, `{"approval_policy":true}`,
		`{"fallback":"missing/model"}`, `{"fallback":"claude/"}`, `{"fallback":"/model"}`, `{"fallback":"claude/bad model"}`,
		`{"permission_mode":"guarded","permissions":{"bash_allow":["["]}}`,
	} {
		config, err := loadText(t, text)
		if err == nil {
			err = config.Validate()
		}
		if err == nil {
			t.Error("accepted", text)
		}
	}
	for text, want := range map[string]string{
		"roles:\n  smol: openai/\n":          "model",
		"roles:\n  watchdog: openai/model\n": "role",
		"unknown_setting: true\n":            "invalid configuration or unknown fields",
	} {
		if _, err := loadText(t, text); err == nil || !strings.Contains(err.Error(), want) || strings.Contains(err.Error(), "openai/") {
			t.Error(text, err)
		}
	}
}

func TestDeferredToolRules(t *testing.T) {
	for text, want := range map[string][2][]string{
		`{"tools":["read"],"deferred_tools":["web_search"]}`:                           {{"web_search"}, {"read", "discover_resources"}},
		`{"tools":["read","discover_tools"],"deferred_tools":["web_search"]}`:          {{"web_search"}, {"read", "discover_resources"}},
		`{"tools":["read"],"deferred_tools":[]}`:                                       {nil, {"read"}},
		`{"tools":["read"],"deferred_tools":["web_search"],"delegation_enabled":true}`: {{"web_search", "delegate"}, {"read", "delegate", "discover_resources"}},
		`{"tools":["read"],"delegation_enabled":true}`:                                 {{"delegate"}, {"read", "delegate", "discover_resources"}},
		`{"tools":["read","search"],"defer_optional_tools":false}`:                     {nil, {"read", "search"}},
		`{"tools":["read","write","edit","bash","jobs","search","ast_search","ask_user_question","inspect"]}`: {
			{"ast_search", "ask_user_question", "inspect"},
			{"read", "write", "edit", "bash", "jobs", "search", "ast_search", "ask_user_question", "inspect", "discover_resources"}},
	} {
		config := mustLoad(t, text)
		if got := config.EffectiveDeferredTools(); !slices.Equal(got, want[0]) {
			t.Error(text, "deferred", got)
		}
		if got := config.EffectiveTools(); want[1] != nil && !slices.Equal(got, want[1]) {
			t.Error(text, "tools", got)
		}
	}
	config := mustLoad(t, `{}`)
	if got := config.EffectiveDeferredTools(); !slices.Equal(got, []string{"web_search", "ask_user_question"}) {
		t.Error("default deferred", got)
	}
	// Explicit names stay first. Minimal names, discovery, and MCP calls stay eager.
	config.Tools = []string{"read", "discover_tools", "web_search", "ask_user_question", "mcp__server__tool"}
	config.DeferredTools = []string{"todo", "read", "discover_tools", "mcp__server__tool"}
	if got := config.EffectiveDeferredTools(); !slices.Equal(got, []string{"todo", "web_search", "ask_user_question"}) {
		t.Error("explicit deferred", got)
	}
}

func TestLegacyToolListsAndKeys(t *testing.T) {
	legacy := mustLoad(t, "tools: [read, write, edit, bash, discover_tools, web_search, ask_user_question]\n")
	want := []string{"read", "search", "write", "edit", "bash", "jobs", "discover_resources", "web_search", "ask_user_question"}
	if !slices.Equal(legacy.Tools, want) {
		t.Error("legacy", legacy.Tools)
	}
	for _, names := range [][]string{{"read", "write", "edit", "bash"}, {"read"}, {}} {
		if got := mustLoad(t, "tools: ["+strings.Join(names, ", ")+"]\n").Tools; !slices.Equal(got, names) {
			t.Error("custom", names, got)
		}
	}
	profile := mustLoad(t, "profile: minimal\nmode: act\ntools:\n  - read\n  - write\nbackend: none\n")
	if profile.Mode != policy.ModeExec || !slices.Equal(profile.Tools, []string{"read", "write"}) || profile.Backend != "none" {
		t.Error("explicit fields beat the profile", profile.Mode, profile.Tools)
	}
	old := mustLoad(t, "max_agents: 3\n")
	path := filepath.Join(t.TempDir(), "saved.yml")
	if err := old.SaveYAML(path); err != nil {
		t.Fatal(err)
	}
	saved, _ := os.ReadFile(path)
	if old.MaxSubagents != 3 || !strings.Contains(string(saved), "max_subagents: 3") || strings.Contains(string(saved), "max_agents") {
		t.Error("max_agents", string(saved))
	}
	if info, err := os.Stat(path); err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Error("permissions", err)
	}
}

func TestPermissionPresets(t *testing.T) {
	for preset, want := range map[policy.PermissionMode]struct {
		from, mode policy.Mode
		approvals  bool
	}{
		policy.PermissionStrict:     {policy.ModeExec, policy.ModePlan, false},
		policy.PermissionGuarded:    {policy.ModePlan, policy.ModeExec, true},
		policy.PermissionPermissive: {policy.ModePlan, policy.ModeExec, true},
		policy.PermissionYolo:       {policy.ModePlan, policy.ModeExec, false},
	} {
		config := DefaultConfig()
		config.PermissionMode, config.Mode, config.ToolApprovals = &preset, want.from, true
		config.ApplyPermissionMode()
		if config.Mode != want.mode || config.ToolApprovals != want.approvals {
			t.Error(preset, config.Mode, config.ToolApprovals)
		}
	}
}

func TestRecordMemberReadsOneValidObject(t *testing.T) {
	record := jsontext.Value(`{"type" : "message", "message":{"role":"user","text":"x"},"prompt_id": 7}`)
	id, ok := recordUint(record, "prompt_id")
	if recordKind(record) != "message" || recordRole(record) != "user" || !ok || id != 7 {
		t.Fatal(recordKind(record), recordRole(record), id, ok)
	}
	for _, bad := range []string{``, `[]`, `{"type":"a"`, `{"type":"a"} x`, `{"type":"a","type":"b"}`, `{"type":1}`} {
		if kind := recordKind(jsontext.Value(bad)); kind != "" {
			t.Error(bad, kind)
		}
	}
}
