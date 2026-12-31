package sandbox

import (
	"os"
	"strings"
	"testing"
)

// The deadline rules of a shell and of a managed job.
func TestShellDeadlineBounds(t *testing.T) {
	_, profile := fixture(t)
	for _, name := range []string{"none", "bubblewrap"} {
		environment := create(t, name, profile)
		for _, accepted := range []uint64{0, 1<<31 - 1} {
			op := shellOp("echo ran")
			op.TimeoutMS = accepted
			output, err := exec1(environment, op)
			if err != nil || output.Stdout != "ran\n" {
				t.Errorf("%s %d: %q %v", name, accepted, output.Stdout, err)
			}
		}
		op := shellOp("echo ran")
		op.TimeoutMS = 1 << 31
		if _, err := exec1(environment, op); err == nil || !strings.Contains(err.Error(), "1..2147483647") {
			t.Errorf("%s: shell maximum: %v", name, err)
		}
		job := Operation{Kind: OpManagedShell, Command: "echo ran", TimeoutMS: 86_400_001}
		if _, err := exec1(environment, job); err == nil || !strings.Contains(err.Error(), "1..86400000") {
			t.Errorf("%s: job maximum: %v", name, err)
		}
		job.TimeoutMS = 0
		if output, err := exec1(environment, job); err != nil || output.Stdout != "ran\n" {
			t.Errorf("%s: service: %q %v", name, output.Stdout, err)
		}
	}
}

func TestShellNamesAMissingWorkingDirectory(t *testing.T) {
	workspace, profile := fixture(t)
	gone := workspace + "/gone-directory"
	if err := os.Mkdir(gone, 0o700); err != nil {
		t.Fatal(err)
	}
	profile.Workspace = gone
	environment := create(t, "none", profile)
	if err := os.Remove(gone); err != nil {
		t.Fatal(err)
	}
	_, err := exec1(environment, shellOp("true"))
	if err == nil {
		t.Fatal("ran in a removed directory")
	}
	for _, want := range []string{"command did not start", "working directory", "gone-directory"} {
		if !strings.Contains(err.Error(), want) {
			t.Error("missing", want, err)
		}
	}
}

func TestHostEnvironmentAndPathsNeedAnOptIn(t *testing.T) {
	workspace, profile := fixture(t)
	outside := strings.TrimSuffix(workspace, "/work") + "/outside"
	t.Setenv("HOST_SENTINEL", "leaked")
	// Provider keys and Spore settings never reach a shell.
	t.Setenv("SPORE_SENTINEL", "setting")
	t.Setenv("OPENAI_API_KEY", "key")
	for _, opted := range []bool{false, true} {
		profile.InheritEnvironment, profile.HostPaths = opted, opted
		environment := create(t, "none", profile)
		output := sandboxRun(t, environment, `printf '%s' "${HOST_SENTINEL:-none}${SPORE_SENTINEL}${OPENAI_API_KEY}"`)
		if want := map[bool]string{false: "none", true: "leaked"}[opted]; output != want {
			t.Error("environment", opted, output)
		}
		read, err := exec1(environment, Operation{Kind: OpRead, Path: outside, Offset: 1, Limit: 5})
		if opted != (err == nil && strings.Contains(read.Stdout, "OUTSIDE")) {
			t.Error("host path", opted, read.Stdout, err)
		}
	}
}

func TestShellHome(t *testing.T) {
	workspace, profile := fixture(t)
	for _, name := range []string{"none", "bubblewrap"} {
		if got := sandboxRun(t, create(t, name, profile), `printf '%s' "$HOME"`); got == "" || got == os.Getenv("HOME") {
			t.Errorf("%s: a temporary home: %q", name, got)
		}
	}
	profile.Home = strings.TrimSuffix(workspace, "/work") + "/shell-home"
	environment := create(t, "none", profile)
	sandboxRun(t, environment, `echo kept >"$HOME/note"`)
	if got := sandboxRun(t, environment, `cat "$HOME/note"`); got != "kept\n" {
		t.Errorf("a stable home: %q", got)
	}
}
