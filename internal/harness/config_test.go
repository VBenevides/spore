package harness

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

func writeTempConfig(t *testing.T, name, text string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), name)
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestYAMLCompatibility(t *testing.T) {
	path := writeTempConfig(t, "config.yaml", "---\n# existing YAML syntax\nprofile: minimal\nbackend: none\ndelegation_enabled: false\nmode: act\nworkspace: &root '/tmp/spore-quoted: workspace 界'\nread_only_roots: [*root]\nmodel: '00123'\ntools: [read, write]\n")
	config, err := LoadConfig(path)
	if err != nil {
		t.Fatal(err)
	}
	if config.Workspace != "/tmp/spore-quoted: workspace 界" || len(config.ReadOnlyRoots) != 1 || config.ReadOnlyRoots[0] != config.Workspace {
		t.Fatalf("workspace/roots = %q %v", config.Workspace, config.ReadOnlyRoots)
	}
	if config.Model == nil || *config.Model != "00123" || !slices.Equal(config.Tools, []string{"read", "write"}) {
		t.Fatalf("model/tools = %v %v", config.Model, config.Tools)
	}
	if config.Mode != policy.ModeExec {
		t.Fatalf("mode = %q", config.Mode)
	}
}

func TestYAMLRejectsMalformed(t *testing.T) {
	for _, text := range []string{
		"backend: none\nbackend: bubblewrap\nsecret_marker: do-not-echo",
		"system: &recursive [*recursive]\nsecret_marker: do-not-echo",
		"---\nbackend: none\n---\nbackend: bubblewrap\nsecret_marker: do-not-echo",
		"unknown_setting: do-not-echo",
		"system: [unterminated\nsecret_marker: do-not-echo",
	} {
		path := writeTempConfig(t, "config.yaml", text)
		_, err := LoadConfig(path)
		if err == nil || err.Error() != InvalidConfiguration {
			t.Fatalf("error = %v for %q", err, text)
		}
		if strings.Contains(err.Error(), "do-not-echo") {
			t.Fatal("error leaks configuration contents")
		}
	}
}

func TestYAML12Booleans(t *testing.T) {
	for _, model := range []string{"off", "on", "yes", "no"} {
		path := writeTempConfig(t, "config.yaml", "backend: none\ndelegation_enabled: false\nprewalk: off\nmodel: "+model+"\n")
		config, err := LoadConfig(path)
		if err != nil {
			t.Fatal(err)
		}
		if config.Model == nil || *config.Model != model || config.Prewalk != PrewalkOff {
			t.Fatalf("model=%v prewalk=%v", config.Model, config.Prewalk)
		}
	}
	path := writeTempConfig(t, "config.yaml", "backend: none\ndelegation_enabled: no\n")
	if _, err := LoadConfig(path); err == nil {
		t.Fatal("YAML 1.1 boolean alias accepted")
	}
}

func TestConfigSizeLimit(t *testing.T) {
	path := writeTempConfig(t, "config.yaml", "system: '"+strings.Repeat("x", 65537)+"'")
	if _, err := LoadConfig(path); err == nil || err.Error() != "configuration exceeds 64 KiB" {
		t.Fatalf("error = %v", err)
	}
}

func TestRoles(t *testing.T) {
	for _, role := range AllRoles {
		parsed, err := ParseRole(string(role))
		if err != nil || parsed != role {
			t.Fatalf("parse %q = %v %v", role, parsed, err)
		}
	}
	if _, err := ParseRole("watchdog"); err == nil || err.Error() != InvalidRole {
		t.Fatal(err)
	}
	route, err := ParseRoleRoute("openai/gpt-4.1-mini")
	if err != nil || route.Provider != models.OpenAI || route.Model != "gpt-4.1-mini" || route.Label() != "openai/gpt-4.1-mini" {
		t.Fatalf("route = %v %v", route, err)
	}
	if _, err := ParseRoleRoute("openai"); err == nil || err.Error() != InvalidRoleRoute {
		t.Fatal(err)
	}
	if _, err := ParseRoleRoute("openai/"); err == nil || err.Error() != InvalidRoleModel {
		t.Fatal(err)
	}
	var object RoleRoute
	if err := json.Unmarshal([]byte(`{"provider":"anthropic","model":"claude-sonnet-4-6"}`), &object); err != nil || object.Provider != models.Anthropic {
		t.Fatalf("object = %v %v", object, err)
	}
	var text RoleRoute
	if err := json.Unmarshal([]byte(`"claude/claude-opus-4-6"`), &text); err != nil || text.Provider != models.Claude {
		t.Fatalf("text = %v %v", text, err)
	}

	config := DefaultConfig()
	provider := models.Codex
	config.Provider = &provider
	config.Roles["smol"] = RoleRoute{models.OpenAI, "gpt-4.1-mini"}
	table := NewRoleTable(&config)
	if table.Resolve(RoleDefault) != (RoleRoute{models.Codex, config.ModelID()}) {
		t.Fatal("default route")
	}
	if table.Resolve(RoleTask) != (RoleRoute{models.OpenAI, "gpt-4.1-mini"}) || table.Resolve(RoleCommit) != table.Resolve(RoleTask) {
		t.Fatal("task fallback")
	}
	if table.Resolve(RolePlan) != table.Resolve(RoleDefault) || table.Resolve(RoleVision) != table.Resolve(RoleDefault) {
		t.Fatal("plan/vision fallback")
	}
}

func TestRoleValidationMessages(t *testing.T) {
	cases := []struct {
		text string
		want string
	}{
		{"roles:\n  watchdog: openai/gpt-4.1\n", InvalidRole},
		{"roles:\n  smol: openai/bad model\n", InvalidRoleModel},
		{"roles:\n  smol: openai\n", InvalidRoleRoute},
		{"prewalk: on\n", InvalidPrewalkRole},
		{"advisor:\n  enabled: true\n  role: smol\n", InvalidAdvisorRole},
	}
	for _, test := range cases {
		path := writeTempConfig(t, "config.yaml", "backend: none\n"+test.text)
		_, err := LoadConfig(path)
		if err == nil || err.Error() != test.want {
			t.Fatalf("text=%q err=%v want=%q", test.text, err, test.want)
		}
	}
}

func TestDefaultModelReasoning(t *testing.T) {
	root := t.TempDir()
	config := DefaultConfig()
	config.StateDir = root
	config.DefaultModels = &DefaultModels{Primary: &DefaultModel{Provider: models.OpenCodeGo, Model: "deepseek-v4-pro", Thinking: effortPtr(models.EffortLow)}}
	config.ResolveReasoning()
	if got := config.DefaultModels.Primary.Thinking; got == nil || *got != models.EffortMax {
		t.Fatalf("thinking = %v", got)
	}
	if err := config.Validate(); err != nil {
		t.Fatal(err)
	}

	config = DefaultConfig()
	config.Provider = kindPtr(models.OpenAI)
	config.Model = stringPtr("gpt-5")
	config.ReasoningEffort = effortPtr(models.EffortHigh)
	if err := config.Validate(); err != nil {
		t.Fatal(err)
	}
	data, err := protocol.Encode(config)
	if err != nil {
		t.Fatal(err)
	}
	decoded := DefaultConfig()
	if err := protocol.Decode(data, &decoded); err != nil {
		t.Fatal(err)
	}
	if decoded.ReasoningEffort == nil || *decoded.ReasoningEffort != models.EffortHigh {
		t.Fatalf("roundtrip reasoning = %v", decoded.ReasoningEffort)
	}
	decoded.Model = stringPtr("gpt-4.1")
	decoded.ResolveReasoning()
	if decoded.ReasoningEffort != nil {
		t.Fatalf("unsupported reasoning kept: %v", *decoded.ReasoningEffort)
	}
}

func TestConfigSaveAndLoadRoundtrip(t *testing.T) {
	root := t.TempDir()
	path := filepath.Join(root, "config.yml")
	config := DefaultConfig()
	config.Backend = "none"
	config.CleanEnvironment = true
	config.Endpoints = map[string]string{"local": "https://example.com/v1"}
	if err := config.SaveYAML(path); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatalf("mode = %v err=%v", info.Mode().Perm(), err)
	}
	loaded, err := LoadConfig(path)
	if err != nil {
		t.Fatal(err)
	}
	if loaded.Backend != "none" || !loaded.CleanEnvironment {
		t.Fatalf("loaded backend=%q clean=%v", loaded.Backend, loaded.CleanEnvironment)
	}
	if loaded.DefaultModels != nil || loaded.Provider != nil {
		t.Fatal("unexpected defaults")
	}
}

func TestConfigLegacyKeys(t *testing.T) {
	path := writeTempConfig(t, "config.yml", "backend: none\nmax_agents: 4\nautomatic_job_response: true\ncompact_background: true\nclean_environment: true\n")
	config, err := LoadConfig(path)
	if err != nil {
		t.Fatal(err)
	}
	if config.MaxSubagents != 4 || !config.CleanEnvironment || !config.AutomaticJobResponse || !config.CompactBackground {
		t.Fatalf("legacy decode = %+v", config)
	}
	data, err := protocol.Encode(config)
	if err != nil {
		t.Fatal(err)
	}
	for _, retired := range []string{"max_agents", "automatic_job_response", "compact_background", "max_subagents"} {
		present := strings.Contains(string(data), `"`+retired+`"`)
		if retired == "max_subagents" && !present || retired != "max_subagents" && present {
			t.Fatalf("key %s present=%v in %s", retired, present, data)
		}
	}
}

func TestPrepareStateSeedsConfig(t *testing.T) {
	root := t.TempDir()
	workspace := filepath.Join(root, "work")
	state := filepath.Join(root, "state")
	if err := os.Mkdir(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace = workspace
	config.StateDir = state
	config.Backend = "none"
	if err := config.PrepareState(); err != nil {
		t.Fatal(err)
	}
	if config.SessionsDir() != filepath.Join(state, "sessions") {
		t.Fatalf("sessions dir = %s", config.SessionsDir())
	}
	for _, name := range []string{"sessions", "agent", "skills", "auth"} {
		if info, err := os.Stat(filepath.Join(state, name)); err != nil || !info.IsDir() {
			t.Fatalf("missing %s", name)
		}
	}
	path := filepath.Join(state, "config.yml")
	if info, err := os.Stat(path); err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatalf("config seed: %v %v", info, err)
	}
	seeded, err := LoadConfig(path)
	if err != nil || seeded.StateDir != config.StateDir || seeded.Workspace != config.Workspace {
		t.Fatalf("seeded = %+v err=%v", seeded, err)
	}
}

func TestConfigPrepareStateRejectsStateInsideWorkspace(t *testing.T) {
	root := t.TempDir()
	workspace := filepath.Join(root, "work")
	if err := os.Mkdir(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace = workspace
	config.StateDir = filepath.Join(workspace, "state")
	config.Backend = "bubblewrap"
	if err := config.PrepareState(); err == nil || err.Error() != "state and credentials cannot be inside mounted project roots" {
		t.Fatalf("err = %v", err)
	}
}

func effortPtr(e models.ReasoningEffort) *models.ReasoningEffort { return &e }
func kindPtr(k models.Kind) *models.Kind                         { return &k }
func stringPtr(s string) *string                                 { return &s }

func TestConfigSerializationParity(t *testing.T) {
	config := DefaultConfig()
	data, err := protocol.Encode(config)
	if err != nil {
		t.Fatal(err)
	}
	text := string(data)
	if strings.Contains(text, `"endpoints"`) || strings.Contains(text, `"role_sources"`) {
		t.Fatalf("empty maps were serialized: %s", text)
	}
	if !strings.Contains(text, `"preset":"spore-regular"`) || !strings.Contains(text, `"pi_sdk":null`) {
		t.Fatalf("composition shape is wrong: %s", text)
	}
	config.Endpoints = map[string]string{"local": "https://example.com/v1"}
	config.Roles = map[string]RoleRoute{string(RoleGeneral): {models.OpenAI, "gpt-4.1"}}
	data, err = protocol.Encode(config)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(data), `"endpoints":{"local":"https://example.com/v1"}`) {
		t.Fatalf("endpoint was lost: %s", data)
	}
	if !strings.Contains(string(data), `"provider":"open_ai"`) {
		t.Fatalf("route provider did not use the catalog name: %s", data)
	}
	var loaded Config
	if err := protocol.Decode(data, &loaded); err != nil {
		t.Fatal(err)
	}
	if loaded.Roles[string(RoleGeneral)] != (RoleRoute{models.OpenAI, "gpt-4.1"}) {
		t.Fatalf("role did not roundtrip: %+v", loaded.Roles)
	}
	route := RoleRoute{models.OpenAI, "gpt-4.1"}
	routeData, err := protocol.Encode(route)
	if err != nil {
		t.Fatal(err)
	}
	if string(routeData) != `{"model":"gpt-4.1","provider":"open_ai"}` {
		t.Fatalf("route JSON = %s", routeData)
	}
}
