package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func inventoryEntries(config Config) map[string]protocol.Setting {
	entries := map[string]protocol.Setting{}
	for _, entry := range SettingsInventory(&config).Entries {
		entries[entry.Key] = entry
	}
	return entries
}

func TestEveryConfigFieldIsASetting(t *testing.T) {
	config := DefaultConfig()
	data, err := json.Marshal(config)
	if err != nil {
		t.Fatal(err)
	}
	fields := map[string]jsontext.Value{}
	if err := json.Unmarshal(data, &fields); err != nil {
		t.Fatal(err)
	}
	// These sections have nested rows or no rows.
	nested := []string{"permissions", "api_proxy", "skills", "git", "extensions", "yolo"}
	for _, key := range protocol.ConfigKeys {
		if _, ok := fields[key]; !ok && !strings.Contains(key, ".") {
			t.Error("no configuration field:", key)
		}
	}
	for key := range fields {
		if !slices.Contains(protocol.ConfigKeys, key) && !slices.Contains(nested, key) {
			t.Error("field without a setting:", key)
		}
	}
	if len(protocol.ConfigKeys) != 71 || len(protocol.Groups) != 8 {
		t.Error("counts", len(protocol.ConfigKeys), len(protocol.Groups))
	}
}

func TestSettingGroups(t *testing.T) {
	for group, keys := range map[string][]string{
		"General": {"git.name", "git.email"},
		"AI Capabilities": {"mode", "permission_mode", "tools", "delegation_enabled", "max_subagents", "prewalk",
			"prewalk_into", "advisor", "modules", "project_trust", "post_edit_diagnostics", "background_checks"},
		"Sandbox": {"backend", "container_image", "sandbox_network", "sandbox_read_only_home", "sandbox_scan_limit",
			"read_only_roots", "writable_roots", "shell_environment", "shell_home"},
		"Compaction": {"compact_reserve_tokens", "compact_threshold_percent", "compact_after_tokens",
			"compact_keep_recent_tokens", "compact_summary_tokens"},
	} {
		for _, key := range keys {
			if got := protocol.Group(key); got != group {
				t.Error(key, got, "want", group)
			}
		}
	}
}

func TestSettingEntriesAreTypedAndBounded(t *testing.T) {
	noDefault := []string{"reasoning_effort", "permission_mode", "fallback", "provider", "model", "git.name", "git.email"}
	entries := inventoryEntries(DefaultConfig())
	for key, entry := range entries {
		if entry.Kind == "" || len(entry.Description) <= 20 {
			t.Error("metadata", key, entry.Kind, entry.Description)
		}
		if slices.Contains([]string{"text", "list", "enum", "number"}, entry.Kind) && entry.MaxLength == 0 {
			t.Error("no bound", key)
		}
		if entry.Restriction != nil || entry.Kind == "action" {
			continue
		}
		if entry.Kind == "read-only" {
			t.Error("no editor", key)
		}
		if !slices.Contains(noDefault, key) && !strings.HasPrefix(key, "default_models.") &&
			(len(entry.Default) == 0 || string(entry.Default) == "null") {
			t.Error("no default", key)
		}
	}
	for _, key := range []string{"backend", "mode", "approval_policy", "tools", "defer_optional_tools",
		"delegation_enabled", "sandbox_network", "sandbox_read_only_home", "read_only_roots"} {
		entry := entries[key]
		if entry.Confirmation == nil || len(*entry.Confirmation) <= 40 || entry.Restriction != nil {
			t.Error("confirmation", key)
		}
	}
	for _, key := range []string{"provider", "model"} {
		if entries[key].Confirmation != nil {
			t.Error("needless confirmation", key)
		}
	}
	for key, label := range map[string]string{"permissions.deny_read": "Blocked paths", "permissions.deny_write": "Read-only paths",
		"permissions.allow_exceptions": "Allowed exceptions", "permissions.writable_roots": "Extra writable roots"} {
		entry := entries[key]
		if entry.Kind != "action" || entry.Group != "Sandbox" || entry.Restriction != nil || protocol.Title(key) != label ||
			!strings.Contains(entry.Application, "restart") || !strings.Contains(entry.Description, label) {
			t.Error("path list", key, entry.Kind, entry.Group, protocol.Title(key))
		}
	}
}

func TestSettingValuesAndRestrictions(t *testing.T) {
	config := DefaultConfig()
	config.ADHD = true
	config.Fallback = &RoleRoute{Provider: models.Claude, Model: "claude-sonnet-4-6"}
	entries := inventoryEntries(config)
	for key, want := range map[string]string{
		"agent_backend": `"spore-regular"`, "fallback": `"claude/claude-sonnet-4-6"`, "adhd": `true`,
		"provider_rotation": `true`, "auto_continue_on_quota": `true`, "web_network": `true`, "defer_optional_tools": `true`,
	} {
		entry := entries[key]
		if string(entry.Value) != want || entry.Restriction != nil {
			t.Error(key, string(entry.Value), entry.Restriction)
		}
	}
	for _, key := range []string{"sandbox_network", "sandbox_read_only_home", "sandbox_scratch_mb"} {
		if entries[key].Restriction != nil {
			t.Error("bubblewrap", key)
		}
	}
	for _, key := range []string{"shell_environment", "shell_home"} {
		entry := entries[key]
		if entry.Kind != "read-only" || entry.Restriction == nil || len(entry.Choices) != 0 || entry.MaxLength != 4096 {
			t.Error(key, entry.Kind, entry.MaxLength)
		}
		update := protocol.SettingsUpdate{Changes: map[string]jsontext.Value{key: jsontext.Value(`"/tmp/shell-home"`)}}
		if update.Validate() == nil {
			t.Error("accepted", key)
		}
	}
	for key, want := range map[string][2]string{
		"compact_reserve_tokens":    {"Compaction reserve tokens", "16384"},
		"compact_threshold_percent": {"Compaction threshold percent", "80"},
		"compact_after_tokens":      {"Compaction after tokens", "0"},
		"defer_optional_tools":      {"Defer optional tools", "true"},
	} {
		if protocol.Title(key) != want[0] || string(protocol.DefaultValue(key)) != want[1] {
			t.Error(key, protocol.Title(key), string(protocol.DefaultValue(key)))
		}
	}
	if protocol.Title("max_subagents") != "Max subagents" || protocol.Kind("context_prune") != "read-only" {
		t.Error("titles")
	}
	config.Backend = "none"
	entries = inventoryEntries(config)
	for _, key := range []string{"sandbox_network", "sandbox_read_only_home", "sandbox_scratch_mb"} {
		if entries[key].Restriction == nil {
			t.Error("not greyed out:", key)
		}
	}
	if !strings.Contains(*entries["sandbox_scratch_mb"].Restriction, "scratch limit") || entries["read_only_roots"].Restriction != nil {
		t.Error("restriction text")
	}
}
