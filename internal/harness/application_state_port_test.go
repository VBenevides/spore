package harness

import (
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
)

func isolatedStateConfig(t *testing.T) Config {
	t.Helper()
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = filepath.Join(root, "work"), filepath.Join(root, "state"), "none"
	config.DelegationEnabled = false
	must(t, os.MkdirAll(config.Workspace, 0o700))
	return config
}

func openStateApplication(t *testing.T, config Config, id *string) *Application {
	t.Helper()
	app, err := OpenApplication(config, "", id)
	must(t, err)
	t.Cleanup(func() { must(t, app.Close()) })
	return app
}

func contextSwitchJournal(t *testing.T, config Config, id string) {
	t.Helper()
	session, _ := newTestSession(t, config.StateDir, id, config.Workspace)
	defer checkTestClose(t, session)
	appendRecords(t, session, said("user", "first question"), said("assistant", "first answer"), said("user", "second question"), said("assistant", "second answer"))
}

func TestModelSwitchKeepsSessionAndCompleteHistory(t *testing.T) {
	config := isolatedStateConfig(t)
	id := "Switch01"
	contextSwitchJournal(t, config, id)
	app := openStateApplication(t, config, &id)
	before := app.Snapshot()
	history := app.History()
	if before["session"] != id || before["history_entries"] != 4 {
		t.Fatal(before)
	}
	must(t, app.SelectModel("opencode-go", "deepseek-v4.1-flash"))
	after := app.Snapshot()
	if after["session"] != id || after["history_entries"] != 4 || !reflect.DeepEqual(app.History(), history) {
		t.Fatal("model switch changed session history", after)
	}
	if after["provider"] != "opencode-go" || after["model"] != "deepseek-v4.1-flash" {
		t.Fatal("model switch did not take effect", after)
	}
}

func TestApplicationReopenRestoresSessionAndCompleteHistory(t *testing.T) {
	config := isolatedStateConfig(t)
	id := "Reopen01"
	contextSwitchJournal(t, config, id)
	first := openStateApplication(t, config, &id)
	before := first.History()
	if first.Snapshot()["history_entries"] != 4 {
		t.Fatal(first.Snapshot())
	}
	config = first.Config()
	must(t, first.Close())
	second := openStateApplication(t, config, &id)
	snapshot := second.Snapshot()
	if snapshot["session"] != id || snapshot["history_entries"] != 4 || !reflect.DeepEqual(second.History(), before) {
		t.Fatal("reopen changed context", snapshot)
	}
}

func inspectionTools(t *testing.T, app *Application) {
	t.Helper()
	var names []string
	for _, tool := range app.Tools() {
		names = append(names, tool.Definition().Name)
	}
	for _, name := range []string{"read", "inspect"} {
		if !slices.Contains(names, name) {
			t.Fatal("missing inspection tool", name, names)
		}
	}
}

func TestForcedHostInspectionOpensWithoutProviderAndLocksExec(t *testing.T) {
	config := isolatedStateConfig(t)
	config.StateDir = filepath.Join(config.Workspace, ".spore")
	config.ForceReadOnlyHost("fixture reason")
	app := openStateApplication(t, config, nil)
	if !app.ReadOnlyHost() || app.ReadOnlyReason() == nil || *app.ReadOnlyReason() != "fixture reason" {
		t.Fatal("inspection reason lost")
	}
	inspectionTools(t, app)
	snapshot := app.Snapshot()
	if snapshot["read_only_host"] != true || snapshot["mode_locked"] != true || snapshot["read_only_reason"] != "fixture reason" || !reflect.DeepEqual(snapshot["inspection_tools"], []string{"read", "inspect"}) {
		t.Fatal(snapshot)
	}
	if err := app.SetMode("exec"); err == nil {
		t.Fatal("read-only host entered exec")
	}
	if err := app.SetModeLive("exec"); err == nil {
		t.Fatal("live mode bypassed host inspection")
	}
	must(t, app.SetMode("plan"))
}

func TestHostInspectionRemainsReadOnlyAcrossApprovalChanges(t *testing.T) {
	config := isolatedStateConfig(t)
	config.StateDir = filepath.Join(config.Workspace, ".spore")
	config.ForceReadOnlyHost("fixture reason")
	must(t, config.PrepareState())
	must(t, SaveApprovalMode(config.StateDir, policy.ApprovalOff))
	must(t, os.MkdirAll(filepath.Join(config.Workspace, ".ssh"), 0o700))
	paths := []string{filepath.Join(config.StateDir, "auth", "auth.json"), filepath.Join(config.Workspace, ".ssh", "id_rsa"), filepath.Join(config.Workspace, ".env")}
	for _, path := range paths {
		must(t, os.WriteFile(path, []byte("fixture\n"), 0o600))
	}
	app := openStateApplication(t, config, nil)
	if !app.ReadOnlyHost() || app.Snapshot()["approval_policy"] != "off" {
		t.Fatal(app.Snapshot())
	}
	for _, mode := range []string{"off", "lax", "strict"} {
		must(t, app.SetApprovalPolicy(&mode))
		loaded := LoadApprovalMode(config.StateDir)
		if string(loaded) != mode || app.Snapshot()["approval_policy"] != mode {
			t.Fatal("approval selection not persisted", mode, loaded)
		}
		for _, path := range paths {
			decision := app.Guard().CheckFileTool("read", map[string]any{"path": path})
			if decision.Action != policy.GuardAsk && decision.Action != policy.GuardDeny {
				t.Fatal("protected read admitted", mode, path, decision)
			}
		}
		if err := app.SetMode("exec"); err == nil {
			t.Fatal("approval change unlocked exec", mode)
		}
		if !reflect.DeepEqual(app.Snapshot()["tools"], []string{"read", "inspect"}) {
			t.Fatal("approval change enabled write tools", app.Snapshot()["tools"])
		}
	}
}

func TestNormalWorkspaceKeepsExecAvailable(t *testing.T) {
	app := openStateApplication(t, isolatedStateConfig(t), nil)
	snapshot := app.Snapshot()
	if app.ReadOnlyHost() || app.ReadOnlyReason() != nil || snapshot["read_only_host"] != false || snapshot["mode_locked"] != false || !reflect.DeepEqual(snapshot["inspection_tools"], []string{}) {
		t.Fatal(snapshot)
	}
	must(t, app.SetMode("exec"))
}
