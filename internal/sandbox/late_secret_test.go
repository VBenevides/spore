package sandbox

import (
	"context"
	"errors"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

// A secret that appears after the sandbox starts is hidden from the next
// command, in the workspace and a reference root, at each path.
func TestLaterSecretsAreHidden(t *testing.T) {
	workspace, profile := fixture(t)
	reference := t.TempDir()
	profile.ReadOnlyRoots = []string{reference}
	environment := create(t, "bubblewrap", profile)
	read := "cat /workspace/late.pem " + workspace + "/late.pem /workspace/new/.env /references/0/.env " +
		reference + "/.env; echo done"
	lines(t, sandboxRun(t, environment, "mkdir new; echo MINE >late.pem; cat late.pem; echo X >new/.env"), "MINE")
	write(t, reference+"/.env", "REF-SECRET", 0o600)
	output, err := environment.Execute(context.Background(), shellOp(read))
	if err != nil || output.Stdout != "done\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
	found, err := environment.Execute(context.Background(), query("REF-SECRET"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(found.Stdout, `"outcome":"no_match"`) {
		t.Fatal(found.Stdout)
	}
}

// A secret that is gone needs no mask, and no empty file takes its place on the
// host.
func TestRemovedSecretLeavesNoPlaceholder(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	if err := os.Remove(workspace + "/sub/.env"); err != nil {
		t.Fatal(err)
	}
	lines(t, sandboxRun(t, environment, "echo ran"), "ran")
	if _, err := os.Lstat(workspace + "/sub/.env"); !os.IsNotExist(err) {
		t.Fatal("a placeholder was created", err)
	}
}

// A link with a secret name cannot be mounted over. Its target is hidden, and
// commands keep running.
func TestSecretLinkHidesItsTarget(t *testing.T) {
	workspace, profile := fixture(t)
	write(t, workspace+"/settings", "LINKED-SECRET", 0o600)
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment, "ln -s ../settings sub/.env.local; ln -s /nowhere .netrc; ln -s /etc/hostname .npmrc && echo done"), "done")
	output, err := environment.Execute(context.Background(), shellOp(
		"cat sub/.env.local settings "+workspace+"/settings; echo done"))
	if err != nil || output.Stdout != "done\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}

// A chain of links that ends at a sandbox path hides the file at its end.
func TestSecretLinkChainHidesItsTarget(t *testing.T) {
	workspace, profile := fixture(t)
	write(t, workspace+"/settings", "LINKED-SECRET", 0o600)
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment, "ln -s /workspace/settings hop && ln -s ../hop sub/.env.local && echo done"), "done")
	output, err := environment.Execute(context.Background(), shellOp("cat sub/.env.local hop settings; echo done"))
	if err != nil || output.Stdout != "done\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}

// A file that appears later counts against the mask limit, and the command does
// not run with it visible.
func TestLaterSecretsKeepTheMaskLimit(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	for i := range maxDenyMasks + 1 {
		write(t, workspace+"/"+string(rune('a'+i%26))+string(rune('a'+i/26))+".pem", "x", 0o600)
	}
	if _, err := environment.Execute(context.Background(), shellOp("echo ran")); err == nil {
		t.Fatal("the command ran")
	}
}

// A command that locks a directory does not stop the commands after it, and the
// directory is hidden from them.
func TestLockedDirectoryIsHidden(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	t.Cleanup(func() { testutil.Check(t, os.Chmod(workspace+"/locked", 0o700)) })
	lines(t, sandboxRun(t, environment, "mkdir locked && echo LOCKED >locked/file && chmod 100 locked && echo done"), "done")
	output, err := environment.Execute(context.Background(), shellOp("cat locked/file; echo ran"))
	if err != nil || output.Stdout != "ran\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}

// A code worker keeps its mounts, so it stops when a secret appears. A new
// worker hides the secret.
func TestCodeWorkerStopsForALaterSecret(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	session, err := environment.CodeSession(RuntimePython)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(session.Shutdown)
	run := func(session CodeSession) (Output, error) {
		return session.Run(context.Background(), `import os; print(os.path.exists("late.pem") and open("late.pem").read() or "none")`, 10_000)
	}
	if output, err := run(session); err != nil || strings.TrimSpace(output.Stdout) != "none" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
	write(t, workspace+"/late.pem", "LATE-SECRET", 0o600)
	if output, err := run(session); !errors.Is(err, ErrDenied) {
		t.Fatal(err, output.Stdout)
	}
	next, err := environment.CodeSession(RuntimePython)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(next.Shutdown)
	if output, err := run(next); err != nil || strings.Contains(output.Stdout, "LATE-SECRET") {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}

// A system file behind a secret name stays readable, unless the workspace holds
// it.
func TestSystemLinkTargetStaysVisible(t *testing.T) {
	folder := t.TempDir()
	if err := os.Symlink("/usr/bin/env", folder+"/cacert.pem"); err != nil {
		t.Fatal(err)
	}
	mask := deniedMask{"/workspace/cacert.pem", false}
	views := mountViews{{"/usr", "/usr"}, {folder, "/workspace"}}
	if got := views.unlinked(mask); len(got) != 0 {
		t.Fatal(got)
	}
	views[1].source = "/usr/bin"
	views = append(views, mountPair{folder, "/links"})
	got := views.unlinked(deniedMask{"/links/cacert.pem", false})
	if !slices.Contains(got, deniedMask{"/workspace/env", false}) {
		t.Fatal(got)
	}
}

// A secret that is replaced loses its mount, so a code worker stops.
func TestCodeWorkerStopsForAReplacedSecret(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	session, err := environment.CodeSession(RuntimeShell)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(session.Shutdown)
	if _, err := session.Run(context.Background(), "echo ready", 10_000); err != nil {
		t.Fatal(err)
	}
	write(t, workspace+"/next", "NEW-SECRET", 0o600)
	if err := os.Rename(workspace+"/next", workspace+"/sub/.env"); err != nil {
		t.Fatal(err)
	}
	if output, err := session.Run(context.Background(), "cat sub/.env", 10_000); !errors.Is(err, ErrDenied) {
		t.Fatal(err, output.Stdout)
	}
}

// A repository that a command makes in a writable root keeps its settings.
func TestNewRepositoryInAWritableRootWorks(t *testing.T) {
	_, profile := fixture(t)
	writable := t.TempDir()
	profile.WritableRoots = []string{writable}
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment, "git init -q "+writable+"/repo && echo done"), "done")
	lines(t, sandboxRun(t, environment, "git -C "+writable+"/repo config core.bare"), "false")
}

// A secret that goes between the scan and the mount needs no mask.
func TestVanishedSecretHasNoMask(t *testing.T) {
	views := mountViews{{t.TempDir(), "/workspace"}}
	if got := views.unlinked(deniedMask{"/workspace/gone.pem", false}); len(got) != 0 {
		t.Fatal(got)
	}
}

// A file that an exception names stays visible and can be removed.
func TestAllowedExceptionsStayVisible(t *testing.T) {
	_, profile := fixture(t)
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment,
		"mkdir -p venv/certifi && echo CERT >venv/certifi/cacert.pem && echo EXAMPLE >.env.example && echo SAMPLE >.env.sample && echo done"), "done")
	lines(t, sandboxRun(t, environment, "cat venv/certifi/cacert.pem .env.example .env.sample"), "CERT", "EXAMPLE", "SAMPLE")
	lines(t, sandboxRun(t, environment, "rm -rf venv && echo removed"), "removed")
}

// An exception opens no other secret, no link, and no write-protected file.
func TestExceptionsOpenNothingElse(t *testing.T) {
	workspace, profile := fixture(t)
	write(t, workspace+"/other.pem", "OTHER-SECRET", 0o600)
	write(t, workspace+"/settings", "LINKED-SECRET", 0o600)
	write(t, workspace+"/.env.sample", "PROTECTED", 0o600)
	if err := os.Symlink("settings", workspace+"/.env.example"); err != nil {
		t.Fatal(err)
	}
	rules := policy.DefaultDenyPaths()
	rules.DenyWrite = append(rules.DenyWrite, "**/.env.sample")
	profile.DenyPaths = &rules
	environment := create(t, "bubblewrap", profile)
	output, err := environment.Execute(context.Background(), shellOp("cat other.pem sub/.env settings .env.example .env.sample; echo done"))
	if err != nil || output.Stdout != "done\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}
