package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strings"
	"testing"
)

func settingsChanges(raw string) SettingsUpdate {
	var changes map[string]jsontext.Value
	if err := json.Unmarshal([]byte(raw), &changes); err != nil {
		panic(err)
	}
	return SettingsUpdate{Revision: 3, Changes: changes}
}

func TestSettingsValidationContract(t *testing.T) {
	for _, raw := range []string{
		`{"tools":["bash","service"]}`, `{"tools":["bash","jobs"]}`, `{"tools":["bash","jobs","service"]}`,
		`{"backend":"docker"}`, `{"backend":"podman"}`,
		`{"tools":["read","debugger","code_worker","mcp","web_search","resources","discover_tools","delegate","todo"]}`,
		`{"tools":["read","mcp__server__run"]}`, `{"model":"custom","provider":"codex","interface.colors":false}`,
		`{"interface.theme":"system"}`, `{"interface.status_preset":"custom"}`, `{"interface.status_segments":[]}`,
		`{"interface.status_segments":["cost","mode","rate"]}`, `{"interface.status_segments":["cache","cache_hit","quota","model"]}`,
		`{"interface.status_segments":["context","cache-hit","throughput","tokens"]}`, `{"interface.colors":false,"interface.theme":"custom"}`,
		`{"git.name":"Agent User"}`, `{"git.email":"agent@example.test"}`, `{"git.name":null}`, `{"git.email":null}`,
		`{"git.name":""}`, `{"git.email":""}`, `{"git.name":"Agent User","git.email":""}`,
		`{"sandbox_network":true}`, `{"sandbox_network":null}`, `{"read_only_roots":[]}`, `{"read_only_roots":null}`,
		`{"read_only_roots":["/","/tmp/reference","/var/lib/spore"]}`,
		`{"compact_keep_recent_tokens":20000}`, `{"compact_keep_recent_tokens":0}`, `{"compact_summary_tokens":16384}`, `{"compact_summary_tokens":0}`,
		`{"session_retention_days":7}`, `{"session_retention_days":0}`, `{"session_retention_days":null}`,
		`{"archived_tool_limit_kb":32}`, `{"archived_tool_limit_kb":0}`, `{"archived_tool_limit_kb":null}`,
	} {
		if err := settingsChanges(raw).Validate(); err != nil {
			t.Error(raw, err)
		}
	}
	for _, raw := range []string{
		`{"tools":["service"]}`, `{"tools":["bash","service","service"]}`, `{"mystery":true}`, `{"backend":"firecracker"}`,
		`{"tools":["read","url_context"]}`,
		`{"tools":["read","read"]}`, `{"tools":["read","unknown_tool"]}`, `{"tools":["read","browser"]}`, `{"tools":["read","runtime_contract"]}`, `{"model":""}`, `{"interface.colors":"yes"}`, `{"endpoint":"https://untrusted"}`,
		`{"interface.theme":"neon"}`, `{"interface.status_preset":"huge"}`, `{"interface.status_segments":["mode","mode"]}`,
		`{"interface.status_segments":["mode","bogus"]}`, `{"interface.status_segments":["session"]}`, `{"interface.status_segments":["version"]}`,
		`{"interface.status_segments":["workspace"]}`, `{"interface.status_segments":["git"]}`, `{"interface.status_segments":"mode"}`,
		`{"interface.status_segments":["ctx","context"]}`, `{"interface.status_segments":["cache","cache-read"]}`,
		`{"git.name":"bad\nname"}`, `{"git.email":"missing-at"}`, `{"git.email":"two@@example.test"}`, `{"git.email":"space @example.test"}`, `{"git.email":true}`,
		`{"sandbox_network":"yes"}`, `{"sandbox_network":1}`, `{"read_only_roots":"/tmp"}`, `{"read_only_roots":[42]}`,
		`{"read_only_roots":["relative/path"]}`, `{"read_only_roots":["./relative"]}`, `{"read_only_roots":[""]}`,
		`{"read_only_roots":["/tmp/a","/tmp/a"]}`, `{"read_only_roots":["/tmp/bad\u0000path"]}`, `{"read_only_roots":["/tmp/bad\npath"]}`,
		`{"session_retention_days":"7"}`, `{"session_retention_days":366}`, `{"archived_tool_limit_kb":-1}`, `{"archived_tool_limit_kb":1025}`,
	} {
		if err := settingsChanges(raw).Validate(); err == nil {
			t.Error("accepted", raw)
		}
	}
	for _, key := range []string{"provider_rotation", "auto_continue_on_quota", "web_network"} {
		for _, raw := range []string{"true", "false"} {
			if err := settingChange(key, raw).Validate(); err != nil {
				t.Error(key, raw, err)
			}
		}
		if err := settingChange(key, `"yes"`).Validate(); err == nil {
			t.Error(key, "accepted string")
		}
	}
	if err := settingChange("web_network", "null").Validate(); err != nil {
		t.Error(err)
	}
	if err := settingChange("web_network", "1").Validate(); err == nil {
		t.Error("web_network accepted a number")
	}
	for _, c := range []struct {
		key            string
		valid, invalid []string
	}{
		{"agent_backend", []string{`"spore-slim"`, `"spore-regular"`, `"pi-rewrite"`, `"spore-native"`, `"pi-native"`, `null`},
			[]string{`"spore-slim "`, `""`, `false`, `0`, `[]`, `{}`, `{"preset":"spore-slim"}`}},
		{"permission_mode", []string{`null`, `"strict"`, `"guarded"`, `"permissive"`, `"yolo"`},
			[]string{`"Strict"`, `"safe"`, `true`, `1`, `"guarded "`}},
	} {
		for _, raw := range c.valid {
			update := settingChange(c.key, raw)
			if err := update.Validate(); err != nil {
				t.Error(c.key, raw, err)
			}
			if c.key == "agent_backend" && !slices.Equal(RestartKeys(update.Changes), []string{c.key}) {
				t.Error("backend change needs restart")
			}
		}
		for _, raw := range c.invalid {
			if err := settingChange(c.key, raw).Validate(); err == nil {
				t.Error(c.key, "accepted", raw)
			}
		}
	}
	for _, count := range []int{32, 33} {
		var roots []string
		for i := range count {
			roots = append(roots, fmt.Sprintf("/tmp/root-%d", i))
		}
		encoded, err := json.Marshal(roots)
		if err != nil {
			t.Fatal(err)
		}
		if err := settingChange("read_only_roots", string(encoded)).Validate(); (err == nil) != (count == 32) {
			t.Error(count, err)
		}
	}
	for _, length := range []int{4096, 4097} {
		encoded, err := json.Marshal([]string{"/" + strings.Repeat("a", length-1)})
		if err != nil {
			t.Fatal(err)
		}
		if err := settingChange("read_only_roots", string(encoded)).Validate(); (err == nil) != (length == 4096) {
			t.Error(length, err)
		}
	}
	var segments []string
	for i := range 11 {
		segments = append(segments, fmt.Sprintf("segment-%d", i))
	}
	encoded, err := json.Marshal(segments)
	if err != nil {
		t.Fatal(err)
	}
	if err := settingChange("interface.status_segments", string(encoded)).Validate(); err == nil {
		t.Error("accepted too many segments")
	}
	if _, err := DecodeRequest([]byte(`{"jsonrpc":"2.0","id":"1","method":"get_settings"}`)); err != nil {
		t.Error(err)
	}
	if _, err := wireRequest("apply_settings", `{"revision":3,"changes":{"mode":"exec"}}`); err != nil {
		t.Error(err)
	}
}

func TestSettingsMetadataContract(t *testing.T) {
	check := func(key string, want any) {
		t.Helper()
		got, err := Canonical(DefaultValue(key))
		if err != nil {
			t.Fatal(err)
		}
		encoded, err := json.Marshal(want, json.Deterministic(true))
		if err != nil || string(got) != string(encoded) {
			t.Error(key, string(got), string(encoded), err)
		}
	}
	check("agent_backend", "spore-regular")
	check("mode", "exec")
	check("delegation_enabled", false)
	check("adhd", false)
	check("tools", DefaultTools)
	check("compact_after_tokens", DefaultCompactAfterTokens)
	check("interface.theme", "dark")
	check("interface.status_preset", "compact")
	check("interface.status_segments", []string{"mode", "model", "quota", "cache_hit", "ctx", "tokens", "rate", "cost"})
	check("sandbox_network", true)
	check("web_network", true)
	check("read_only_roots", []string{})
	check("permission_mode", nil)
	for _, key := range slices.Concat(ConfigKeys, InterfaceKeys) {
		value := DefaultValue(key)
		if string(value) != "null" && strings.ContainsAny(DisplayValue(value), `{}"`) {
			t.Error(key, DisplayValue(value))
		}
	}
	if DisplayValue(DefaultValue("quota")) != "none" || DisplayValue(jsontext.Value(`{"enabled":true,"max_chars":4096}`)) != "enabled: true · max_chars: 4096" {
		t.Error("setting display leaked raw JSON")
	}
	for _, c := range []struct{ key, kind, title, group string }{
		{"agent_backend", "enum", "Backend", Groups[2]},
		{"backend", "enum", "Default sandbox backend", Groups[3]},
		{"sandbox_network", "boolean", "Sandbox network", Groups[3]},
		{"read_only_roots", "list", "Read-only mounts", Groups[3]},
		{"git.name", "text", "Name", Groups[0]}, {"git.email", "text", "Email", Groups[0]},
		{"permission_mode", "enum", "Permission mode", Groups[2]},
	} {
		if Kind(c.key) != c.kind || Title(c.key) != c.title || Group(c.key) != c.group {
			t.Error(c.key, Kind(c.key), Title(c.key), Group(c.key))
		}
	}
	for _, key := range []string{"session_retention_days", "archived_tool_limit_kb", "workspace", "state_dir", "auto_resume", "profile"} {
		if Group(key) != Groups[0] {
			t.Error(key, Group(key))
		}
	}
	for key, limit := range map[string]int{"git.name": 256, "git.email": 254, "read_only_roots": 4096} {
		if MaxLength(key) != limit {
			t.Error(key, MaxLength(key))
		}
	}
	for _, key := range []string{"git.name", "git.email", "permission_mode", "sandbox_network", "read_only_roots", "web_network"} {
		if !slices.Contains(ConfigKeys, key) || !slices.Contains(resettable, key) {
			t.Error(key, "missing config or reset rule")
		}
	}
	if !strings.Contains(Description("backend"), "/sandbox") || Group("tools") != Groups[2] || Groups[2] != "AI Capabilities" || Groups[3] != "Sandbox" {
		t.Error("settings groups or descriptions differ")
	}
	if len(StatusSegments) != 10 || Kind("interface.status_segments") != "list" {
		t.Error("status segment contract differs")
	}
	for alias, want := range map[string]string{"cache-hit": "cache_hit", "bogus": "", "git": ""} {
		got, ok := CanonicalStatusSegment(alias)
		if got != want || ok != (want != "") {
			t.Error(alias, got, ok)
		}
	}
	for key, want := range map[string][]string{"agent_backend": {`"spore-slim"`, `"spore-regular"`}, "permission_mode": {`null`, `"strict"`, `"guarded"`, `"permissive"`, `"yolo"`},
		"backend": {`"bubblewrap"`, `"none"`}, "sandbox_network": {`false`, `true`}, "web_network": {`false`, `true`}} {
		choices := Choices(key)
		if len(choices) != len(want) {
			t.Fatal(key, choices)
		}
		for i, value := range choices {
			if string(value) != want[i] {
				t.Error(key, string(value), want[i])
			}
		}
	}
	if len(Choices("interface.status_segments")) != 0 || len(Choices("read_only_roots")) != 0 {
		t.Error("custom lists offer fixed choices")
	}
}

func TestToolsMenuOmitsHiddenAndDerivedTools(t *testing.T) {
	for _, name := range []string{"todo", "delegate", "checks", "discover_tools", "resources"} {
		if slices.Contains(ToolChoices, name) || slices.Contains(OptionalToolChoices, name) {
			t.Errorf("%s remains a selectable tool", name)
		}
		for _, choice := range Choices("tools") {
			if string(choice) == fmt.Sprintf("%q", name) {
				t.Errorf("%s remains in settings metadata", name)
			}
		}
		// Existing trusted configuration must remain readable.
		if err := settingsChanges(fmt.Sprintf(`{"tools":["read","bash","jobs",%q]}`, name)).Validate(); err != nil {
			t.Errorf("legacy %s setting: %v", name, err)
		}
	}
}

func TestHiddenChecksStillRequireExecutionTools(t *testing.T) {
	for _, changes := range []string{
		`{"tools":["checks"]}`,
		`{"tools":["bash","checks"]}`,
		`{"tools":["jobs","checks"]}`,
	} {
		if err := settingsChanges(changes).Validate(); err == nil {
			t.Errorf("accepted checks without both jobs and bash: %s", changes)
		}
	}
}

func TestToolChoicesAndRestartRules(t *testing.T) {
	if !slices.Equal(MinimalToolChoices, []string{"read", "search", "write", "edit", "bash", "jobs", "service"}) ||
		!slices.Equal(ToolChoices, slices.Concat(MinimalToolChoices, OptionalToolChoices)) || OptionalToolChoices[0] != "discover_resources" || !slices.Contains(DefaultTools, "service") {
		t.Error("tool order differs")
	}
	choices := Choices("tools")
	if len(choices) != len(ToolChoices) {
		t.Fatal(choices)
	}
	for i, raw := range choices {
		var name string
		if json.Unmarshal(raw, &name) != nil || name != ToolChoices[i] {
			t.Error(i, string(raw))
		}
	}
	live := []string{"mode", "compact_reserve_tokens", "compact_threshold_percent", "compact_after_tokens", "compact_keep_recent_tokens", "compact_summary_tokens", "job_budget_ms", "state_dir", "session_retention_days", "archived_tool_limit_kb"}
	seen := map[string]bool{}
	for _, key := range restartKeys {
		if !slices.Contains(ConfigKeys, key) || seen[key] || slices.Contains(live, key) {
			t.Error(key, "invalid restart rule")
		}
		seen[key] = true
	}
	for _, key := range ConfigKeys {
		if !seen[key] && !slices.Contains(live, key) {
			t.Error(key, "has no restart rule")
		}
	}
	update := settingsChanges(`{"tools":["read"],"mode":"exec","sandbox_network":true}`)
	if keys := RestartKeys(update.Changes); !slices.Equal(keys, []string{"sandbox_network", "tools"}) {
		t.Error(keys)
	}
	if keys := RestartKeys(settingsChanges(`{"mode":"plan"}`).Changes); len(keys) != 0 {
		t.Error(keys)
	}
	if Kind("web_network") != "boolean" || Title("web_network") != "Web network" || !seen["web_network"] {
		t.Error("web network metadata differs")
	}
}
