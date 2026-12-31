//go:build unix

package sandbox

import (
	"context"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

func TestLaunchFailureNamesTheCauseWithoutSecrets(t *testing.T) {
	command := exec.Command("/nonexistent/spore-test-program", "--token=SECRET-ARGUMENT-VALUE")
	command.Env = []string{"API_KEY=SECRET-ENVIRONMENT-VALUE"}
	command.Dir = os.TempDir()
	for _, cause := range []error{fs.ErrNotExist, fs.ErrPermission, syscall.EIO} {
		text := launchFailure(command, cause).Error()
		if strings.Contains(text, "SECRET") || strings.Contains(text, "API_KEY") {
			t.Error(text)
		}
	}
	text := launchFailure(command, fs.ErrNotExist).Error()
	if !strings.Contains(text, "the program /nonexistent/spore-test-program was not found") {
		t.Error(text)
	}
	command = exec.Command("/bin/sh")
	command.Dir = "/nonexistent/spore-test-directory"
	text = launchFailure(command, fs.ErrNotExist).Error()
	if !strings.Contains(text, "the working directory /nonexistent/spore-test-directory does not exist") {
		t.Error(text)
	}
}

func TestSharedEnvironmentOverridesInShellAndJobs(t *testing.T) {
	environment := hostEnvironment(t, Profile{
		Workspace:         t.TempDir(),
		Environment:       map[string]string{"LANG": "old"},
		SharedEnvironment: map[string]string{"SONAR_TOKEN": "test-token", "LANG": "shared", "EMPTY": ""},
	})
	for _, kind := range []OperationKind{OpShell, OpManagedShell} {
		output, err := exec1(environment, Operation{Kind: kind, TimeoutMS: 1000,
			Command: `printf '%s:%s:%s' "$SONAR_TOKEN" "$LANG" "${EMPTY-unset}"`})
		if err != nil || output.Stdout != "test-token:shared:" {
			t.Error(kind, output, err)
		}
	}
}

func TestHeadOnlySupervisionKeepsTheLeadingBytes(t *testing.T) {
	ctx := context.Background()
	command := exec.Command("/bin/sh", "-c", `seq 1 1000; printf 'TAIL-MARKER\n'`)
	output, err := supervise(ctx, ctx, command, supervision{timeoutMS: 1000, visibleLimit: 512, captureRoot: t.TempDir()})
	if err != nil || !output.Truncated || !strings.HasPrefix(output.Stdout, "1\n2\n") || strings.Contains(output.Stdout, "TAIL-MARKER") ||
		strings.Contains(output.Stdout, "[output truncated:") {
		t.Fatal(output, err)
	}
	if full := contents(captureIn(t, output.Stderr) + "/stdout"); !strings.Contains(full, "TAIL-MARKER") {
		t.Error("the capture lost the tail")
	}
}

func TestScratchRootOwnsPrivateDirectories(t *testing.T) {
	base := t.TempDir() + "/shell/session9"
	for _, prefix := range []string{"spore-lsp-", "spore-mcp-"} {
		directory, err := privateDirectory(base, prefix)
		if err != nil || filepath.Dir(directory) != base {
			t.Error(directory, err)
		}
	}
	if entries, err := os.ReadDir(base); err != nil || len(entries) != 2 {
		t.Error(entries, err)
	}
}
