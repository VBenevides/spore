package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func liveApp(t *testing.T, edit func(*Config)) *Application {
	t.Helper()
	t.Setenv(models.OpenAI.APIKeyVariable(), "sk-test-live")
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(root, "state"), "none"
	kind, model := models.OpenAI, "gpt-5.1"
	config.Provider, config.Model = &kind, &model
	config.DefaultModels = &DefaultModels{Primary: &DefaultModel{Provider: kind, Model: "gpt-5.1-mini"}}
	edit(&config)
	app, err := OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, app) })
	return app
}

func apply(t *testing.T, app *Application, key, value string) {
	t.Helper()
	revision, err := NewSettingsStore(filepath.Join(app.config.StateDir, "settings.json")).Load()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := app.ApplySettings(protocol.SettingsUpdate{Revision: revision.Revision,
		Changes: map[string]jsontext.Value{key: jsontext.Value(value)}}); err != nil {
		t.Fatal(key, err)
	}
}

func TestSavedSettingsReachTheRunningSession(t *testing.T) {
	budget := uint64(5)
	app := liveApp(t, func(c *Config) { c.JobBudgetMS = &budget })
	if got := app.jobBudget.Load(); got != 5 {
		t.Fatal("configured job budget", got)
	}
	apply(t, app, "job_budget_ms", "700")
	if got := app.jobBudget.Load(); got != 700 {
		t.Fatal("saved job budget", got)
	}
	apply(t, app, "compact_keep_recent_tokens", "1234")
	apply(t, app, "compact_summary_tokens", "2345")
	if app.context.RecentBudget() != 1234 || app.context.SummaryTokens() != 2345 {
		t.Fatal("compaction", app.context.RecentBudget(), app.context.SummaryTokens())
	}
}

func TestClearingThePinMovesToADefaultRoute(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	if err := app.SelectModel("openai", "gpt-5.1"); err != nil {
		t.Fatal(err)
	}
	apply(t, app, "pinned_model", "null")
	if app.config.PinnedModel != nil || app.config.ModelID() != "gpt-5.1-mini" {
		t.Fatal(app.config.PinnedModel, app.config.ModelID())
	}
}

func TestInvalidBackendIsNotSaved(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	store := NewSettingsStore(filepath.Join(app.config.StateDir, "settings.json"))
	before, _ := store.Load()
	_, err := app.SaveSettings(protocol.SettingsUpdate{Revision: before.Revision,
		Changes: map[string]jsontext.Value{"agent_backend": jsontext.Value(`"nope"`)}})
	after, _ := store.Load()
	if err == nil || after.Revision != before.Revision {
		t.Fatal(err, after.Revision)
	}
}

func TestChosenApprovalPolicyRemovesThePreset(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	path := ConfigPath(app.config.StateDir)
	saved := app.config
	preset := policy.PermissionYolo
	saved.PermissionMode = &preset
	if err := saved.SaveYAML(path); err != nil {
		t.Fatal(err)
	}
	mode := "lax"
	if err := app.SetApprovalPolicy(&mode); err != nil {
		t.Fatal(err)
	}
	loaded, err := LoadConfig(path)
	if err != nil || loaded.PermissionMode != nil || LoadApprovalMode(app.config.StateDir) != policy.ApprovalLax {
		t.Fatal(err, loaded.PermissionMode)
	}
}

func TestTurnEndArchivesCoveredRecords(t *testing.T) {
	root := t.TempDir()
	script := filepath.Join(root, "script.json")
	reply := `{"reply":{"text":"ok","tool_calls":[],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"stop"}}`
	if err := os.WriteFile(script, []byte("["+reply+"]"), 0o600); err != nil {
		t.Fatal(err)
	}
	app := liveApp(t, func(c *Config) { c.Script = &script })
	for _, record := range []string{
		`{"type":"message","message":{"role":"user","text":"` + strings.Repeat("u", 100_000) + `"}}`,
		`{"type":"message","message":{"role":"assistant","text":"a"}}`,
		`{"type":"message","message":{"role":"user","text":"active"}}`,
		`{"type":"context_checkpoint","through":2,"active_from":4,"summary":"first summary"}`,
	} {
		if err := app.session.Append(jsontext.Value(record)); err != nil {
			t.Fatal(err)
		}
	}
	if app.session.Archive() != nil {
		t.Fatal("archived before the turn")
	}
	events := make(chan agent.Event, 256)
	if _, err := app.RunPrompt(t.Context(), "next", events); err != nil {
		t.Fatal(err)
	}
	if archive := app.session.Archive(); archive == nil || archive.Archived() != 3 {
		t.Fatal("kept the covered records", archive)
	}
}

func TestChosenModeSurvivesANewSession(t *testing.T) {
	app := liveApp(t, func(c *Config) { c.Mode = policy.ModeExec })
	apply(t, app, "mode", `"plan"`)
	records, err := ReadLiveRecords(app.config.StateDir, app.SessionID())
	if err != nil || !strings.Contains(string(records[len(records)-1]), `"mode":"plan"`) {
		t.Fatal("unrecorded mode", err)
	}
	if err := app.SwitchSession(nil); err != nil {
		t.Fatal(err)
	}
	if app.config.Mode != policy.ModePlan {
		t.Fatal(app.config.Mode)
	}
}
