package harness

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestSessionYoloSurvivesRestartWithoutLeaking(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	config := app.Config()
	first := app.SessionID()
	if app.config.Yolo {
		t.Fatal("new session enabled YOLO")
	}
	on := true
	if err := app.SetYolo(&on); err != nil {
		t.Fatal(err)
	}
	if err := app.SwitchSession(nil); err != nil {
		t.Fatal(err)
	}
	second := app.SessionID()
	if app.config.Yolo || app.agent.Policy().PermissionMode() == policy.PermissionYolo {
		t.Fatal("YOLO leaked into a new session")
	}
	if err := app.SwitchSession(&first); err != nil {
		t.Fatal(err)
	}
	if !app.config.Yolo || app.agent.Policy().PermissionMode() != policy.PermissionYolo {
		t.Fatal("switch did not restore YOLO")
	}
	if err := app.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenApplication(config, "", &first)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reopened)
	if !reopened.config.Yolo || reopened.config.Mode != policy.ModeExec || reopened.agent.Policy().UniformApprovals() {
		t.Fatal("restart lost YOLO or enabled fallback approvals")
	}
	on = false
	if err := reopened.SetYolo(&on); err != nil {
		t.Fatal(err)
	}
	if sessionYolo(config.StateDir, first) {
		t.Fatal("disabling YOLO was not saved")
	}
	if err := reopened.SwitchSession(&second); err != nil {
		t.Fatal(err)
	}
	if err := reopened.SwitchSession(&first); err != nil {
		t.Fatal(err)
	}
	if reopened.config.Yolo {
		t.Fatal("disabled YOLO was restored")
	}
}

func TestSessionYoloDefaultsOffAndRejectsUnsafeFiles(t *testing.T) {
	state := t.TempDir()
	const session = "YoloTest"
	if sessionYolo(state, session) {
		t.Fatal("missing file enabled YOLO")
	}
	if err := saveSessionYolo(state, session, true); err != nil {
		t.Fatal(err)
	}
	dir, _ := scopeDir(state, session)
	path := filepath.Join(dir, "yolo.json")
	info, err := os.Stat(path)
	if err != nil || info.Mode().Perm() != 0o600 || !sessionYolo(state, session) {
		t.Fatal(info, err)
	}
	for _, data := range []string{`{}`, `{"enabled":false}`, `{"enabled":null}`, `{"enabled":"true"}`, `{"enabled":true,"extra":true}`, `{`} {
		if err := os.WriteFile(path, []byte(data), 0o600); err != nil {
			t.Fatal(err)
		}
		if sessionYolo(state, session) {
			t.Fatalf("unsafe or false state enabled YOLO: %s", data)
		}
	}
	if err := saveSessionYolo(state, session, true); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.StateDir, config.ReadOnlyHost = state, true
	restoreSessionYolo(&config, session)
	if config.Yolo {
		t.Fatal("read-only host restored YOLO")
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if sessionYolo(state, session) {
		t.Fatal("non-private file enabled YOLO")
	}
	if err := os.Rename(path, path+".real"); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path+".real", 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(path+".real", path); err != nil {
		t.Fatal(err)
	}
	if sessionYolo(state, session) {
		t.Fatal("symlink enabled YOLO")
	}
}
