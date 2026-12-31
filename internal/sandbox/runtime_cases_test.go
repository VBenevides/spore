//go:build unix

package sandbox

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func session(t *testing.T, runtime Runtime, command *exec.Cmd) CodeSession {
	t.Helper()
	ctx := context.Background()
	worker, err := startCodeSession(ctx, runtime, command)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(worker.Shutdown)
	return worker
}

func shellWorker(t *testing.T) CodeSession {
	return session(t, RuntimeShell, exec.Command("/bin/sh"))
}

// deaf never reads its input.
func deaf(t *testing.T) CodeSession {
	return session(t, RuntimeShell, exec.Command("/bin/sh", "-c", "sleep 30"))
}

func TestSessionDeadlines(t *testing.T) {
	ctx := context.Background()
	large := "#" + strings.Repeat("x", MaxCodeBytes-1)
	within := func(limit time.Duration, started time.Time) {
		t.Helper()
		if elapsed := time.Since(started); elapsed >= limit {
			t.Error("slow", elapsed)
		}
	}
	worker := deaf(t)
	started := time.Now()
	if _, err := worker.Run(ctx, large, 300); err == nil || !strings.Contains(err.Error(), "deadline exceeded") {
		t.Error(err)
	}
	within(5*time.Second, started)
	if _, err := worker.Run(ctx, "echo hi", 300); err == nil || !strings.Contains(err.Error(), "stopped") {
		t.Error(err)
	}

	cancelled, cancel := context.WithCancel(ctx)
	time.AfterFunc(150*time.Millisecond, cancel)
	started = time.Now()
	worker = deaf(t)
	if _, err := worker.Run(cancelled, large, 30_000); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	within(5*time.Second, started)
	started = time.Now()
	worker.Shutdown()
	within(5*time.Second, started)

	worker = shellWorker(t)
	first := make(chan Output, 1)
	go func() {
		output, err := worker.Run(ctx, "sleep 2", 10_000)
		if err != nil {
			t.Error(err)
		}
		first <- output
	}()
	time.Sleep(200 * time.Millisecond)
	started = time.Now()
	if _, err := worker.Run(ctx, "echo late", 250); err == nil || !strings.Contains(err.Error(), "waiting for the session") {
		t.Error(err)
	}
	within(1500*time.Millisecond, started)
	if output := <-first; strings.Contains(output.Stdout, "late") {
		t.Error("a late request ran", output.Stdout)
	}
	if _, err := worker.Run(cancelled, "echo x", 1000); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	if output, err := worker.Run(ctx, "echo ok", 2000); err != nil || strings.TrimSpace(output.Stdout) != "ok" {
		t.Error(output, err)
	}
}

func TestSessionFraming(t *testing.T) {
	ctx := context.Background()
	run := func(worker CodeSession, code string) Output {
		t.Helper()
		output, err := worker.Run(ctx, code, 3000)
		if err != nil {
			t.Fatal(code, err)
		}
		return output
	}
	worker := shellWorker(t)
	run(worker, "KEEP=ok")
	for code, want := range map[string]string{"printf x": "x", "printf ''": "", `printf 'h\303\251llo'`: "héllo",
		`printf 'a\nb'`: "a\nb", `printf 'a\nb\n'`: "a\nb\n", "echo done": "done\n", `printf "$KEEP"`: "ok"} {
		if got := run(worker, code).Stdout; got != want {
			t.Errorf("%s: %q", code, got)
		}
	}
	if output := run(worker, `head -c 400000 /dev/zero | tr '\0' a`); !output.Truncated || len(output.Stdout) > maxSessionOutput ||
		strings.Trim(output.Stdout, "a") != "" {
		t.Error(len(output.Stdout), output.Truncated)
	}
	if got := run(shellWorker(t), "printf a; sleep 0.1; printf b; sleep 0.1; printf c").Stdout; got != "abc" {
		t.Error(got)
	}
	if _, err := os.Stat("/usr/bin/python3"); err != nil {
		t.Skip(err)
	}
	python := session(t, RuntimePython, exec.Command("/usr/bin/python3", RuntimePython.launchArguments()...))
	run(python, "keep = 41")
	for code, want := range map[string]string{"print('x', end='')": "x", "print('', end='')": "", "print('héllo ☃', end='')": "héllo ☃",
		`print('a\nb', end='')`: "a\nb", `print('a\nb')`: "a\nb\n", "print(keep + 1, end='')": "42"} {
		if got := run(python, code).Stdout; got != want {
			t.Errorf("%s: %q", code, got)
		}
	}
}

func TestShellProcesses(t *testing.T) {
	t.Setenv("SPORE_POLICY_SENTINEL_SECRET", "sentinel-value")
	t.Setenv("HOST_MARKER", "host")
	root := t.TempDir()
	environment := hostEnvironment(t, Profile{Workspace: root, Scratch: t.TempDir()})
	output := sh(t, environment, `printf hello; printf failure >&2; exit 7`)
	if output.ExitCode != 7 || output.Stdout != "hello" || output.Stderr != "failure" {
		t.Error(output)
	}
	said(t, environment, `printf %s "${SPORE_POLICY_SENTINEL_SECRET:-absent}"`, "absent")
	said(t, environment, `printf %s "$NO_COLOR"`, "1")
	if sh(t, environment, "false | true").ExitCode == 0 {
		t.Error("the pipeline hid a failure")
	}
	if sh(t, environment, `printf %s "$HOME"`).Stdout == "" {
		t.Error("no home")
	}
	said(t, hostEnvironment(t, Profile{Workspace: root, Environment: map[string]string{"PATH": "/spore/custom/bin"}}), `printf %s "$PATH"`, "/spore/custom/bin")

	for _, inherit := range []bool{true, false} {
		environment := hostEnvironment(t, Profile{Workspace: root, InheritEnvironment: inherit})
		value, home, _ := strings.Cut(sh(t, environment, `printf %s "$HOST_MARKER"; printf ' %s' "$HOME"`).Stdout, " ")
		if (value == "host") != inherit || (home == os.Getenv("HOME")) != inherit {
			t.Error(inherit, value, home)
		}
	}

	home := t.TempDir() + "/trial-home"
	stable := hostEnvironment(t, Profile{Workspace: root, Home: home, InheritEnvironment: true})
	both := home + "\n" + home
	said(t, stable, `printf '%s\n%s\n' "$HOME" "$TMPDIR"; printf persisted > "$HOME/marker"`, both)
	said(t, stable, `cat "$HOME/marker"; printf '%s\n%s\n' "$HOME" "$TMPDIR"`, "persisted"+both)
	if info, err := os.Stat(home); err != nil || info.Mode().Perm() != 0o700 {
		t.Error(info, err)
	}
	if output, err := exec1(stable, Operation{Kind: OpManagedShell, Command: `printf %s "$HOME"`, TimeoutMS: 1000}); err != nil || output.Stdout != home {
		t.Error(output, err)
	}

	outside := t.TempDir() + "/outside.txt"
	put(t, outside, "secret\n")
	for _, host := range []bool{true, false} {
		for _, write := range []bool{true, false} {
			if _, err := ResolvePath(&Profile{Workspace: root, HostPaths: host}, outside, write); (err == nil) != host {
				t.Error(host, write, err)
			}
		}
	}

	if _, err := exec1(environment, Operation{Kind: OpShell, Command: "sleep 30 & wait", TimeoutMS: 30}); err == nil || !strings.Contains(err.Error(), "deadline") {
		t.Error(err)
	}
	running := make(chan error, 1)
	go func() {
		_, err := exec1(environment, Operation{Kind: OpShell, Command: "sleep 30", TimeoutMS: 10_000})
		running <- err
	}()
	time.Sleep(50 * time.Millisecond)
	testutil.Check(t, environment.Shutdown())
	select {
	case err := <-running:
		if err == nil {
			t.Error("the command finished")
		}
	case <-time.After(2 * time.Second):
		t.Error("shutdown left the command")
	}
}

func TestLargeShellOutputKeepsHeadAndTail(t *testing.T) {
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir(), Scratch: t.TempDir()})
	output := sh(t, environment, `printf 'HEAD-MARK\n'; head -c 200000 /dev/zero | tr '\0' x; printf '\nTAIL-MARK-END\n'`)
	raw := contents(captureIn(t, output.Stderr) + "/stdout")
	info, err := os.Stat(captureIn(t, output.Stderr))
	if !output.Truncated || !strings.Contains(output.Stdout, "HEAD-MARK") || !strings.HasSuffix(output.Stdout, "TAIL-MARK-END\n") ||
		len(output.Stdout) > 50*1024 || len(raw) != 200_025 || !strings.HasPrefix(raw, "HEAD-MARK\n") ||
		!strings.HasSuffix(raw, "TAIL-MARK-END\n") || err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Error(len(output.Stdout), len(raw), err)
	}
	output = sh(t, environment, `printf 'HEAD-MARK\n'; seq 1 10000; printf 'MIDDLE MARKER\n'; seq 10001 20000; printf 'TAIL-MARK-END\n'`)
	if output.ExitCode != 0 || !output.Truncated || !strings.Contains(output.Stdout, "HEAD-MARK") || strings.Contains(output.Stdout, "MIDDLE MARKER") ||
		!strings.HasSuffix(output.Stdout, "TAIL-MARK-END\n") || len(output.Stdout) > 50*1024 {
		t.Error(output.ExitCode, len(output.Stdout))
	}
	output = sh(t, environment, `seq 1 20000 >&2; printf 'final failure reason\n' >&2; exit 9`)
	if output.ExitCode != 9 || !output.Truncated || !strings.HasPrefix(output.Stderr, "1\n2\n") ||
		!strings.Contains(output.Stderr, "final failure reason\n") || len(output.Stderr) > 50*1024 {
		t.Error(output.ExitCode, len(output.Stderr))
	}
	output = sh(t, environment, `printf '\033[31mred\033[0m\rprogress 1\033[K\rprogress 2\033[K\n'; seq 1 20000; printf '\033[32mFINAL\033[0m summary\n'`)
	raw = contents(captureIn(t, output.Stderr) + "/stdout")
	if !output.Truncated || !strings.Contains(output.Stdout, "progress 2") || !strings.HasSuffix(output.Stdout, "FINAL summary\n") ||
		len(output.Stdout) > 50*1024 || strings.ContainsAny(output.Stdout, "\r\x1b") || !strings.ContainsAny(raw, "\x1b") ||
		!strings.Contains(raw, "\r") || !strings.Contains(raw, "progress 1") || !strings.Contains(raw, "FINAL") {
		t.Error(len(output.Stdout), len(raw))
	}
}
