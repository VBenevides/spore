package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

func settingsUpdate(t *testing.T, revision uint64, changes map[string]any) protocol.SettingsUpdate {
	t.Helper()
	converted := map[string]jsontext.Value{}
	for key, value := range changes {
		data, err := json.Marshal(value)
		if err != nil {
			t.Fatal(err)
		}
		converted[key] = data
	}
	return protocol.SettingsUpdate{Revision: revision, Changes: converted}
}

func TestSettingsInventoryAndSavedValues(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	store := NewSettingsStore(filepath.Join(state, "settings.json"))
	config := DefaultConfig()
	config.StateDir = state
	config.Workspace = t.TempDir()
	snapshot, err := store.Snapshot(&config)
	if err != nil {
		t.Fatal(err)
	}
	if snapshot.Revision != 0 || len(snapshot.Entries) == 0 {
		t.Fatalf("snapshot revision=%d entries=%d", snapshot.Revision, len(snapshot.Entries))
	}
	keys := map[string]protocol.Setting{}
	for _, entry := range snapshot.Entries {
		keys[entry.Key] = entry
	}
	for _, key := range []string{"backend", "approval_policy", "yolo", "roles.general", "guard.outside_read", "api_proxy.port", "git.name", "default_models.primary", "interface.colors", "permissions.deny_read", "permissions.bash_allow", "extensions.typst", "extensions.typst.installed", "goals.manage", "auth.codex", "auth.openai-compatible"} {
		if _, ok := keys[key]; !ok {
			t.Fatalf("missing row %q", key)
		}
	}
	if _, present := keys["writable_roots"]; present {
		t.Fatal("hidden key writable_roots is shown")
	}
	if _, err := protocol.Encode(snapshot); err != nil {
		t.Fatalf("snapshot is not serializable: %v", err)
	}
	saved, err := store.Apply(settingsUpdate(t, 0, map[string]any{"interface.colors": false}))
	if err != nil {
		t.Fatal(err)
	}
	if saved.Revision != 1 || string(saved.Values["interface.colors"]) != "false" {
		t.Fatalf("saved = %+v", saved)
	}
	snapshot, err = store.Snapshot(&config)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range snapshot.Entries {
		if entry.Key == "interface.colors" {
			if string(entry.Value) != "false" || string(entry.Saved) != "false" || entry.Source != "saved user default" {
				t.Fatalf("saved interface row = %+v", entry)
			}
		}
	}
	if _, err := store.Apply(settingsUpdate(t, 0, map[string]any{"interface.theme": "dark"})); err == nil || !strings.Contains(err.Error(), "settings changed; reload before applying") {
		t.Fatalf("stale revision error = %v", err)
	}
	if _, err := os.Stat(filepath.Join(state, "settings.json")); err != nil {
		t.Fatal(err)
	}
	info, _ := os.Stat(filepath.Join(state, "settings.json"))
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("settings mode = %v", info.Mode().Perm())
	}
}

func TestSettingsApprovalPolicyPromptAndGuardLists(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	store := NewSettingsStore(filepath.Join(state, "settings.json"))
	config := DefaultConfig()
	config.StateDir = state
	config.Workspace = t.TempDir()
	saved, err := store.Apply(settingsUpdate(t, 0, map[string]any{"approval_policy": "strict"}))
	if err != nil {
		t.Fatal(err)
	}
	if saved.Revision != 1 {
		t.Fatalf("revision = %d", saved.Revision)
	}
	if mode := LoadApprovalMode(state); mode != policy.ApprovalStrict {
		t.Fatalf("approval mode = %q", mode)
	}
	persisted, err := LoadConfig(ConfigPath(state))
	if err != nil {
		t.Fatal(err)
	}
	if persisted.PermissionMode != nil {
		t.Fatalf("saved permission_mode was not cleared: %v", *persisted.PermissionMode)
	}
	revision, permissions, err := store.GuardLists()
	if err != nil || revision != 1 || len(permissions.BashDeny) == 0 {
		t.Fatalf("guard lists revision=%d permissions=%v err=%v", revision, permissions.BashDeny, err)
	}
	add := "git push"
	if err := store.EditGuardList(&revision, "bash_deny", "add", nil, &add); err != nil {
		t.Fatal(err)
	}
	revision, permissions, err = store.GuardLists()
	if err != nil || revision != 2 {
		t.Fatalf("revision after add = %d, %v", revision, err)
	}
	if permissions.BashDeny[len(permissions.BashDeny)-1] != add {
		t.Fatalf("added row missing: %v", permissions.BashDeny)
	}
	if err := store.EditGuardList(&revision, "bash_deny", "add", nil, &add); err == nil || !strings.Contains(err.Error(), "already exists") {
		t.Fatalf("duplicate row error = %v", err)
	}
	if err := store.EditGuardList(&revision, "bash_deny", "delete", nil, nil); err == nil {
		t.Fatal("delete without index succeeded")
	}
	if err := store.EditGuardList(&revision, "unknown", "add", nil, &add); err == nil || !strings.Contains(err.Error(), "unknown guard list") {
		t.Fatalf("unknown list error = %v", err)
	}
	stale := uint64(1)
	if err := store.EditGuardList(&stale, "bash_deny", "reset", nil, nil); err == nil || !strings.Contains(err.Error(), "settings changed") {
		t.Fatalf("stale guard edit error = %v", err)
	}
}

func TestSettingsLegacyMigrationAndSymlinks(t *testing.T) {
	root := t.TempDir()
	path := filepath.Join(root, "settings.json")
	if err := os.WriteFile(path, []byte(`{"revision":3,"values":{"max_agents":4}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	store := NewSettingsStore(path)
	saved, err := store.Load()
	if err != nil {
		t.Fatal(err)
	}
	if saved.Revision != 3 || string(saved.Values["max_subagents"]) != "4" {
		t.Fatalf("saved = %+v", saved)
	}
	if _, present := saved.Values["max_agents"]; present {
		t.Fatal("legacy key remained")
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Load(); err == nil || !strings.Contains(err.Error(), "private bounded regular file") {
		t.Fatalf("shared mode error = %v", err)
	}
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(root, "link.jsonl")
	if err := os.Symlink(path, link); err != nil {
		t.Fatal(err)
	}
	symlinkStore := NewSettingsStore(link)
	if _, err := symlinkStore.Load(); err == nil || !strings.Contains(err.Error(), "Too many levels") {
		t.Fatalf("symlink error = %v", err)
	}
}

func TestSettingsCompatibleEndpointFlow(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	store := NewSettingsStore(filepath.Join(state, "settings.json"))
	config := DefaultConfig()
	config.StateDir = state
	config.Workspace = t.TempDir()
	kind := models.Kind(protocol.EndpointPrefix + "test")
	if err := store.ConfigureCompatible(kind, "http://127.0.0.1:1234/v1", "custom-model"); err != nil {
		t.Fatal(err)
	}
	persisted, err := LoadConfig(ConfigPath(state))
	if err != nil {
		t.Fatal(err)
	}
	if persisted.Provider == nil || *persisted.Provider != kind || persisted.Endpoint == nil || *persisted.Endpoint != "http://127.0.0.1:1234/v1" {
		t.Fatalf("persisted route = %+v", persisted)
	}
	if persisted.Endpoints["test"] != "http://127.0.0.1:1234/v1" {
		t.Fatalf("endpoints = %v", persisted.Endpoints)
	}
	inUse, err := store.EndpointInUse(kind)
	if err != nil || !inUse {
		t.Fatalf("endpoint in use = %v, %v", inUse, err)
	}
	snapshot, err := store.Snapshot(&config)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, entry := range snapshot.Entries {
		if entry.Key == "auth.oapi_test" {
			found = true
			if !strings.Contains(string(entry.Value), "127.0.0.1:1234") {
				t.Fatalf("auth endpoint leaked details or missed origin: %s", entry.Value)
			}
		}
	}
	if !found {
		t.Fatal("auth.oapi_test row missing")
	}
	if err := store.RemoveEndpoint(kind); err != nil {
		t.Fatal(err)
	}
	persisted, err = LoadConfig(ConfigPath(state))
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := persisted.Endpoints["test"]; ok {
		t.Fatal("endpoint was not removed")
	}
	if err := store.ConfigureCompatible(models.OpenAI, "http://127.0.0.1:1234/v1", "m"); err == nil || !strings.Contains(err.Error(), "not an OpenAI-compatible endpoint") {
		t.Fatalf("non-compatible error = %v", err)
	}
	if err := store.ConfigureCompatible(kind, "http://user:secret@127.0.0.1:1234/v1", "m"); err == nil {
		t.Fatal("endpoint with credentials was accepted")
	}
}

func TestApplyDefaultsLegacySettings(t *testing.T) {
	state := t.TempDir()
	values := map[string]jsontext.Value{
		"provider":         jsontext.Value(`"openai"`),
		"model":            jsontext.Value(`"gpt-saved"`),
		"interface.colors": jsontext.Value(`false`),
	}
	saved := SavedSettings{Revision: 1, Values: values}
	data, err := protocol.Encode(saved)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(state, "settings.json"), data, 0o600); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.StateDir = state
	if err := ApplyDefaults(&config, nil); err != nil {
		t.Fatal(err)
	}
	if config.Provider == nil || *config.Provider != models.OpenAI || config.Model == nil || *config.Model != "gpt-saved" {
		t.Fatalf("applied config provider=%v model=%v", config.Provider, config.Model)
	}
	config2 := DefaultConfig()
	config2.StateDir = state
	cliModel := "cli-model"
	config2.Model = &cliModel
	if err := ApplyDefaults(&config2, []string{"--model", "cli-model"}); err != nil {
		t.Fatal(err)
	}
	if !config2.DefaultModelOverride || config2.Model == nil || *config2.Model != "cli-model" {
		t.Fatalf("launch override config model=%v override=%v", config2.Model, config2.DefaultModelOverride)
	}
}

func newSettingsFixture(t *testing.T) (*SettingsStore, string) {
	t.Helper()
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	return NewSettingsStore(filepath.Join(state, "settings.json")), state
}

func TestSettingsRefusedValuesSaveNothing(t *testing.T) {
	store, state := newSettingsFixture(t)
	for _, value := range []any{"", false, 0, map[string]any{}, map[string]any{"preset": "spore-slim"}, "spore-slim "} {
		if _, err := store.Apply(settingsUpdate(t, 0, map[string]any{"agent_backend": value})); err == nil {
			t.Fatal("accepted", value)
		}
		saved, err := store.Load()
		if _, statErr := os.Lstat(ConfigPath(state)); err != nil || saved.Revision != 0 || !os.IsNotExist(statErr) {
			t.Fatal("saved a refused value", value, saved.Revision, err, statErr)
		}
	}
}

func TestSettingsSaveIsPrivateAndRevisioned(t *testing.T) {
	store, state := newSettingsFixture(t)
	apply := func(revision uint64, changes map[string]any) error {
		_, err := store.Apply(settingsUpdate(t, revision, changes))
		return err
	}
	if err := apply(0, map[string]any{"model": "saved", "interface.colors": false}); err != nil {
		t.Fatal(err)
	}
	if apply(0, map[string]any{"model": "stale"}) == nil {
		t.Fatal("accepted a stale revision")
	}
	for _, path := range []string{store.Path(), ConfigPath(state)} {
		if info, err := os.Stat(path); err != nil || info.Mode().Perm() != 0o600 {
			t.Fatal(path, info, err)
		}
	}
	saved, err := store.Load()
	if _, inSettings := saved.Values["model"]; err != nil || inSettings || saved.Revision != 1 {
		t.Fatal(saved, err)
	}
	// Each update advances the revision, also for an unchanged value.
	if err := apply(1, map[string]any{"model": "saved"}); err != nil {
		t.Fatal(err)
	}
	for _, change := range []map[string]any{{"endpoint": "bad"}, {"interface.colors": "no"}} {
		if apply(2, change) == nil {
			t.Fatal("accepted", change)
		}
	}
	config, err := LoadConfig(ConfigPath(state))
	if err != nil || config.Model == nil || *config.Model != "saved" {
		t.Fatal(config.Model, err)
	}
	if saved, err := store.Load(); err != nil || saved.Revision != 2 || string(saved.Values["interface.colors"]) != "false" {
		t.Fatal(saved, err)
	}
}

func TestSettingsRefuseLinksAndDamagedConfig(t *testing.T) {
	store, state := newSettingsFixture(t)
	target := filepath.Join(state, "target")
	if err := os.WriteFile(target, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, store.Path()); err != nil {
		t.Fatal(err)
	}
	_, loadErr := store.Load()
	_, applyErr := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "bad"}))
	if data, err := os.ReadFile(target); loadErr == nil || applyErr == nil || err != nil || string(data) != "keep" {
		t.Fatal(loadErr, applyErr, string(data), err)
	}

	// A parse error does not repeat the file content.
	store, state = newSettingsFixture(t)
	if err := os.WriteFile(ConfigPath(state), []byte("backend: [unclosed\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "saved"}))
	if err == nil || err.Error() != "saved configuration is invalid" {
		t.Fatal(err)
	}
}
