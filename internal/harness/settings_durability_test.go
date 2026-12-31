package harness

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"
)

// Retain the directory-failure checks from the retired workspace.
func TestSettingsDirectoryFailurePreservesDurableRevision(t *testing.T) {
	store, state := newSettingsFixture(t)
	saved, err := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "saved", "interface.colors": false}))
	if err != nil || saved.Revision != 1 {
		t.Fatal(saved, err)
	}
	before, err := os.ReadFile(store.Path())
	if err != nil {
		t.Fatal(err)
	}
	configBefore, err := os.ReadFile(ConfigPath(state))
	if err != nil {
		t.Fatal(err)
	}

	// Replace only the test state directory with a regular file.
	moved := state + ".moved"
	if err := os.Rename(state, moved); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(state, []byte("not a directory"), 0o600); err != nil {
		t.Fatal(err)
	}
	_, applyErr := store.Apply(settingsUpdate(t, 1, map[string]any{"model": "next", "interface.colors": true}))
	if err := os.Remove(state); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(moved, state); err != nil {
		t.Fatal(err)
	}
	if applyErr == nil || applyErr.Error() == "" {
		t.Fatal("directory failure was not reported")
	}
	for path, want := range map[string][]byte{store.Path(): before, ConfigPath(state): configBefore} {
		if got, err := os.ReadFile(path); err != nil || !bytes.Equal(got, want) {
			t.Fatal(path, "changed after a failed write", err)
		}
	}
	reloaded, err := NewSettingsStore(store.Path()).Load()
	if _, hasModel := reloaded.Values["model"]; err != nil || reloaded.Revision != 1 || hasModel || string(reloaded.Values["interface.colors"]) != "false" {
		t.Fatal(reloaded, err)
	}
	config, err := LoadConfig(ConfigPath(state))
	if err != nil || config.Model == nil || *config.Model != "saved" {
		t.Fatal(config.Model, err)
	}
	entries, err := os.ReadDir(state)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		switch entry.Name() {
		case "settings.json", "settings.lock", "config.yml":
		default:
			t.Error("unexpected temporary file", entry.Name())
		}
	}
	next, err := store.Apply(settingsUpdate(t, 1, map[string]any{"model": "next"}))
	if err != nil || next.Revision != 2 {
		t.Fatal(next, err)
	}
}

func TestSettingsMissingStateIsPrivateWithoutTemporaryFiles(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state", "inner")
	store := NewSettingsStore(filepath.Join(state, "settings.json"))
	saved, err := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "next"}))
	if err != nil || saved.Revision != 1 {
		t.Fatal(saved, err)
	}
	if info, err := os.Stat(state); err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatal("state directory is not private", info, err)
	}
	entries, err := os.ReadDir(state)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		switch entry.Name() {
		case "settings.json", "settings.lock", "config.yml":
		default:
			t.Error("unexpected temporary file", entry.Name())
		}
	}
}

func TestSettingsRejectedWritePreservesDurableRevision(t *testing.T) {
	store, state := newSettingsFixture(t)
	saved, err := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "saved"}))
	if err != nil || saved.Revision != 1 {
		t.Fatal(saved, err)
	}
	if _, err := store.Apply(settingsUpdate(t, 0, map[string]any{"model": "next"})); err == nil {
		t.Fatal("stale revision was accepted")
	}
	reloaded, err := store.Load()
	if _, hasModel := reloaded.Values["model"]; err != nil || reloaded.Revision != saved.Revision || hasModel {
		t.Fatal(reloaded, err)
	}
	config, err := LoadConfig(ConfigPath(state))
	if err != nil || config.Model == nil || *config.Model != "saved" {
		t.Fatal(config.Model, err)
	}
}
