package harness

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// Startup starts one git process for each scope, and none for explicit values.
func TestGitIdentityStartsOneProcessForEachScope(t *testing.T) {
	root := t.TempDir()
	real, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git is not installed")
	}
	log := filepath.Join(root, "git.log")
	shim := "#!/bin/sh\necho \"$*\" >> '" + log + "'\nexec '" + real + "' \"$@\"\n"
	if err := os.WriteFile(filepath.Join(root, "git"), []byte(shim), 0o700); err != nil {
		t.Fatal(err)
	}
	global := filepath.Join(root, "global")
	config := "[user]\n name = first\n name = last\n email = g@example.test\n"
	if err := os.WriteFile(global, []byte(config), 0o600); err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(root, "w")
	if output, err := exec.Command(real, "init", "-q", workspace).CombinedOutput(); err != nil {
		t.Fatal(err, string(output))
	}
	// An invalid local value gives the global value.
	if output, err := exec.Command(real, "-C", workspace, "config", "user.email", "not an email").CombinedOutput(); err != nil {
		t.Fatal(err, string(output))
	}
	t.Setenv("PATH", root+string(os.PathListSeparator)+os.Getenv("PATH"))
	explicit := "x@example.test"
	ResolveGitIdentityWithGlobal(workspace, GitIdentity{Name: &explicit, Email: &explicit}, global, true)
	if _, err := os.Stat(log); !os.IsNotExist(err) {
		t.Fatal("explicit values started git", err)
	}
	got := ResolveGitIdentityWithGlobal(workspace, GitIdentity{}, global, true)
	if got.Name == nil || *got.Name != "last" || got.Email == nil || *got.Email != "g@example.test" ||
		got.EmailInherited.Source != GitGlobal {
		t.Fatal(got)
	}
	data, err := os.ReadFile(log)
	if err != nil || strings.Count(string(data), "\n") != 2 {
		t.Fatal(string(data), err)
	}
}

func openStartup(t *testing.T, config Config, resume *string) (*Application, error) {
	t.Helper()
	app, err := OpenApplication(config, "", resume)
	if err == nil {
		t.Cleanup(func() { _ = app.Close() })
	}
	return app, err
}

func startupConfig(t *testing.T) Config {
	t.Helper()
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace = filepath.Join(root, "w")
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	if err := os.Mkdir(config.Workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	return config
}

// E1: a new state directory holds a durable session after startup.
func TestStartupWithANewState(t *testing.T) {
	config := startupConfig(t)
	app, err := openStartup(t, config, nil)
	if err != nil {
		t.Fatal(err)
	}
	session := app.session
	if session.shared.unsynced != 0 || session.shared.deferred != 0 || session.RecordCount() == 0 {
		t.Fatal(session.shared.unsynced, session.shared.deferred, session.RecordCount())
	}
	current := app.jobs.current
	if current.store.durable.Load() {
		t.Fatal("a session without jobs synced the job directories")
	}
	record := jobRecord{}
	_ = current.store.save(&record) // an invalid record does not reach the disk
	if current.store.durable.Load() {
		t.Fatal("synced for a refused record")
	}
	if err := current.store.syncDirectories(); err != nil || !current.store.durable.Load() {
		t.Fatal(err)
	}
}

// E3: a failed initialization keeps its error text.
func TestStartupFailureText(t *testing.T) {
	config := startupConfig(t)
	missing := "Ab3dE9xZ"
	if _, err := openStartup(t, config, &missing); err == nil || err.Error() != "session does not exist" {
		t.Fatal(err)
	}
	app, err := openStartup(t, config, nil)
	if err != nil {
		t.Fatal(err)
	}
	id := app.session.SessionID()
	if err := app.Close(); err != nil {
		t.Fatal(err)
	}
	other := config
	other.Workspace = t.TempDir()
	if _, err := openStartup(t, other, &id); err == nil || err.Error() != "session belongs to another workspace" {
		t.Fatal(err)
	}
	jobs := filepath.Join(config.StateDir, "jobs", id)
	if err := os.RemoveAll(jobs); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(jobs, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := openStartup(t, config, &id); err == nil || !strings.Contains(err.Error(), "job storage must be an owner-only directory") {
		t.Fatal(err)
	}
}
