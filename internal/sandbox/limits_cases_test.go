//go:build unix

package sandbox

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestProcessQuota(t *testing.T) {
	root := t.TempDir()
	one := uint32(1)
	environment := hostEnvironment(t, Profile{Workspace: root, AllowUnsandboxed: true, Quota: QuotaRequest{MaxProcesses: &one}})
	if report := environment.Quota(); report.AggregateProcesses == nil || *report.AggregateProcesses != 1 {
		t.Fatal(report)
	}
	command := shellOp("true")
	reached := func() {
		t.Helper()
		if _, err := exec1(environment, command); err == nil || !strings.Contains(err.Error(), "execution quota reached") {
			t.Fatal(err)
		}
	}
	done := make(chan error)
	go func() {
		_, err := exec1(environment, Operation{Kind: OpManagedShell, Command: "touch started && sleep 1", TimeoutMS: 10_000})
		done <- err
	}()
	for deadline := time.Now().Add(5 * time.Second); ; time.Sleep(10 * time.Millisecond) {
		if _, err := os.Stat(root + "/started"); err == nil {
			break
		} else if time.Now().After(deadline) {
			t.Fatal("the first operation did not start")
		}
	}
	reached()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if _, err := exec1(environment, command); err != nil {
		t.Fatal(err)
	}

	// Code workers and commands share the budget.
	worker, err := environment.CodeSession(RuntimeShell)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := environment.CodeSession(RuntimeShell); err == nil {
		t.Fatal("a second worker started")
	}
	reached()
	worker.Shutdown()
	if _, err := exec1(environment, command); err != nil {
		t.Fatal(err)
	}
	second, err := environment.CodeSession(RuntimeShell)
	if err != nil {
		t.Fatal(err)
	}
	second.Shutdown()
	testutil.Check(t, environment.Shutdown())
	if _, err := environment.CodeSession(RuntimeShell); err == nil {
		t.Fatal("a worker started after shutdown")
	}
}

func TestQuotasNeedABackendThatEnforcesThem(t *testing.T) {
	root := t.TempDir()
	memory, tmp, millis := uint64(64*mib), uint64(4*mib), uint32(500)
	for name, request := range map[string]QuotaRequest{"memory_bytes": {MemoryBytes: &memory}, "tmp_bytes": {TmpBytes: &tmp}} {
		if _, err := (&DirectBackend{}).Create(context.Background(), Profile{Workspace: root, Quota: request}); err == nil || !strings.Contains(err.Error(), name) {
			t.Error(name, err)
		}
	}
	if report := hostEnvironment(t, Profile{Workspace: root}).Quota(); report.Request != (QuotaRequest{}) || report.AggregateMemoryBytes != nil {
		t.Error(report)
	}
	if got := limitArguments(QuotaRequest{}); !slices.Equal(got, []string{"--pids-limit", "128", "--memory", "1073741824", "--cpus", "1.000"}) {
		t.Error(got)
	}
	memory = 256 * mib
	if got := limitArguments(QuotaRequest{MemoryBytes: &memory, CPUMillis: &millis}); !slices.Equal(got, []string{"--pids-limit", "128", "--memory", "268435456", "--cpus", "0.500"}) {
		t.Error(got)
	}
	tmp = 2 * mib
	if got := tmpfsArguments(QuotaRequest{TmpBytes: &tmp}); got[1] != "/tmp:rw,nosuid,nodev,size=2097152,mode=1777" || got[3] != "/home/agent:rw,nosuid,nodev,size=16777216,mode=1777" {
		t.Error(got)
	}
}

// captureIn returns the capture directory that the text names.
func captureIn(t *testing.T, text string) string {
	t.Helper()
	_, rest, found := strings.Cut(text, "Full output: ")
	if !found {
		t.Fatal("no capture:", text)
	}
	path, _, _ := strings.Cut(rest, " (private")
	path, _, _ = strings.Cut(path, "\n")
	return path
}

func TestCapturesStayInTheSessionRoot(t *testing.T) {
	workspace := t.TempDir()
	start := func() (Environment, string) {
		captures, err := canonical(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		return hostEnvironment(t, Profile{Workspace: workspace, Scratch: captures, ReadOnlyRoots: []string{captures}}), captures
	}
	environment, captures := start()
	read := func(path string, offset int) string {
		output, err := exec1(environment, Operation{Kind: OpRead, Path: path, Offset: offset, Limit: 1})
		if err != nil {
			t.Fatal(err)
		}
		return output.Stdout
	}
	output := sh(t, environment, `for i in $(seq 1 3000); do printf 'out-%s\n' "$i"; printf 'err-%s\n' "$i" >&2; done; exit 7`)
	path := captureIn(t, output.Stderr)
	if !output.Truncated || output.ExitCode != 7 || filepath.Dir(path) != captures {
		t.Fatal(output.ExitCode, path, captures)
	}
	for stream, marker := range map[string]string{"stdout": "out-1500", "stderr": "err-1500"} {
		if !strings.Contains(read(path+"/"+stream, 1500), marker) {
			t.Error("no", marker)
		}
		refused(t, environment, Operation{Kind: OpWrite, Path: path + "/" + stream, Content: "overwrite"})
	}
	other, _ := start()
	refused(t, other, Operation{Kind: OpRead, Path: path + "/stdout", Offset: 1, Limit: 1})

	_, err := exec1(environment, Operation{Kind: OpShell, TimeoutMS: 300,
		Command: `printf 'once\n' >> counter; printf 'partial stdout\n'; printf 'partial stderr\n' >&2; sleep 30 & wait`})
	if !errors.Is(err, ErrFailed) {
		t.Fatal(err)
	}
	for _, want := range []string{"command deadline exceeded", "process group terminated", "command was not retried", "partial stdout", "partial stderr"} {
		if !strings.Contains(err.Error(), want) {
			t.Error("missing", want, err)
		}
	}
	late := captureIn(t, err.Error())
	info, statErr := os.Stat(late)
	if filepath.Dir(late) != captures || statErr != nil || info.Mode().Perm()&0o077 != 0 ||
		contents(late+"/stdout") != "partial stdout\n" || contents(late+"/stderr") != "partial stderr\n" || contents(workspace+"/counter") != "once\n" {
		t.Error(late, statErr)
	}
	_, err = exec1(environment, Operation{Kind: OpShell, TimeoutMS: 500,
		Command: "i=0; while [ $i -lt 5000 ]; do printf '界'; i=$((i+1)); done; sleep 30"})
	if err == nil || !strings.Contains(err.Error(), "command deadline exceeded") || len(err.Error()) >= 18000 || !utf8.ValidString(err.Error()) {
		t.Error(err)
	}
}

func TestLargeShellStreams(t *testing.T) {
	root := t.TempDir()
	environment := hostEnvironment(t, Profile{Workspace: root, Scratch: t.TempDir()})
	output, err := exec1(environment, Operation{Kind: OpShell, TimeoutMS: 10_000,
		Command: `head -c 9437184 /dev/zero | tr '\000' x; printf '\nstdout-end\n'; head -c 9437184 /dev/zero | tr '\000' y >&2; printf '\nstderr-end\n' >&2; printf once > marker`})
	if err != nil || output.ExitCode != 0 || !output.Truncated || !strings.HasSuffix(output.Stdout, "stdout-end\n") ||
		!strings.Contains(output.Stderr, "stderr-end") || len(output.Stdout) > 50*1024 || contents(root+"/marker") != "once" {
		t.Fatal(err, output.ExitCode, output.Truncated, len(output.Stdout))
	}
	path := captureIn(t, output.Stderr)
	for _, stream := range []string{"stdout", "stderr"} {
		if info, err := os.Stat(path + "/" + stream); err != nil || info.Size() != 9_437_184+12 {
			t.Error(stream, info, err)
		}
	}
	output = sh(t, environment, "seq 1 3000")
	if !output.Truncated || !strings.HasSuffix(output.Stdout, "3000\n") || strings.Count(output.Stdout, "\n") > 2000 || !strings.HasPrefix(output.Stdout, "1\n") {
		t.Error(output.Stdout[:40])
	}
	// A command without a deadline still obeys a cancellation.
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(100*time.Millisecond, cancel)
	_, err = environment.Execute(ctx, Operation{Kind: OpShell, Command: "printf started > begun; sleep 30; printf forbidden > after"})
	if _, statErr := os.Stat(root + "/after"); !errors.Is(err, ErrCancelled) || statErr == nil {
		t.Error(err)
	}
	if output, err := exec1(environment, Operation{Kind: OpShell, Command: "printf no-deadline"}); err != nil || output.Stdout != "no-deadline" {
		t.Error(output, err)
	}
}

func TestDocumentBytesNeverGiveEditReceipts(t *testing.T) {
	root := t.TempDir()
	environment := hostEnvironment(t, Profile{Workspace: root})
	read := func(path string) Operation { return Operation{Kind: OpRead, Path: path, Offset: 1, Limit: 200} }
	for name, data := range map[string]string{"disguised.txt": "%PDF-1.4\nplain ASCII PDF", "plain.pdf": "plain text", "book.bin": "PK\x03\x04payload"} {
		put(t, root+"/"+name, data)
		refused(t, environment, read(name))
		if contents(root+"/"+name) != data {
			t.Error("changed", name)
		}
	}
	put(t, root+"/file.txt", "original")
	output, err := exec1(environment, read("file.txt"))
	if err != nil {
		t.Fatal(err)
	}
	version, _, _ := strings.Cut(strings.TrimPrefix(output.Stdout, "Version: "), "\n")
	put(t, root+"/file.txt", "%PDF-1.4\noriginal")
	refused(t, environment, Operation{Kind: OpVerifiedEdit, Path: "file.txt", OldText: "original", NewText: "changed",
		ExpectedSHA256: version, ReadStart: 1, ReadEnd: 1})
	if contents(root+"/file.txt") != "%PDF-1.4\noriginal" {
		t.Error("the document changed")
	}
}

func TestOnlyExactInspectionsRunInPlanMode(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	enabled := policy.NewToolPolicy(policy.ModePlan, "bash")
	call := func(tools policy.ToolPolicy, command string) error {
		return tools.AuthorizeCall(ctx, "bash", false, map[string]any{"command": command})
	}
	for _, command := range []string{"pwd", "git status --short", "git diff --stat"} {
		if err := call(enabled, command); err != nil {
			t.Error(command, err)
		}
	}
	for _, command := range []string{"pwd; touch effect", "pwd && true", "pwd | cat", "$(pwd)", "`pwd`", "pwd > file", "X=1 pwd",
		"git -c alias.x='!touch effect' x", "git status --short\n", " git status --short", "git diff --ext-diff",
		"python -c 'print(1)'", "node file", "make test", "npm test", "cargo test", "bash -c pwd", "env pwd", "pwd\x00"} {
		if _, ok := policy.ClassifyInspection(command); ok || call(enabled, command) == nil {
			t.Error("admitted", command)
		}
	}
	if call(policy.NewToolPolicy(policy.ModePlan), "pwd") == nil {
		t.Error("the tool is not enabled")
	}
	cancel()
	if call(enabled, "pwd") == nil {
		t.Error("allowed after cancellation")
	}
}

func TestInspectionsIgnoreShellAndGitHooks(t *testing.T) {
	for _, name := range []string{"none", "bubblewrap"} {
		t.Run(name, func(t *testing.T) {
			root := t.TempDir()
			put(t, root+"/hook.sh", "touch effect\n")
			for _, arguments := range [][]string{{"init", "-q", root}, {"-C", root, "config", "core.fsmonitor", "sh hook.sh"}} {
				if out, err := exec.Command("/usr/bin/git", arguments...).CombinedOutput(); err != nil {
					t.Fatal(err, string(out))
				}
			}
			profile := Profile{Workspace: root, Environment: map[string]string{"BASH_ENV": "hook.sh", "GIT_PAGER": "sh hook.sh"}}
			backend, err := SelectBackendWithWorker(name, os.Args[0])
			if err != nil {
				t.Fatal(err)
			}
			createError(t, backend, profile)
			profile.Environment = nil
			environment := create(t, name, profile)
			for _, command := range []string{"pwd", "git status --short", "git diff --stat"} {
				inspection, _ := policy.ClassifyInspection(command)
				output, err := exec1(environment, Operation{Kind: OpInspect, Inspection: inspection, TimeoutMS: 1000})
				if err != nil || output.ExitCode != 0 {
					t.Error(command, output.Stderr, err)
				}
			}
			if _, err := os.Stat(root + "/effect"); err == nil {
				t.Error("a hook ran")
			}
		})
	}
}

func TestASTSearchRefusesBadArguments(t *testing.T) {
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir()})
	search := func(path, pattern, language string, limit int) Operation {
		return Operation{Kind: OpASTSearch, Path: path, Pattern: pattern, Language: language, Limit: limit}
	}
	refused(t, environment, search(".", "", "rust", 10), search(".", "foo()", "unsupported", 10),
		search(".", "foo()", "rust", 201), search("missing", "foo()", "rust", 10))
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := environment.Execute(ctx, search(".", "foo()", "rust", 10)); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
}

func TestLimitsReachTheCommand(t *testing.T) {
	allowed := func(limits Limits) []uint16 {
		environment := hostEnvironment(t, Profile{Workspace: t.TempDir(), Limits: limits})
		fields := strings.Fields(sh(t, environment, "grep Cpus_allowed_list /proc/self/status").Stdout)
		cpus, err := ParseCPUList(fields[len(fields)-1])
		if err != nil {
			t.Fatal(err)
		}
		return cpus
	}
	host, err := currentCPUs()
	if err != nil {
		t.Fatal(err)
	}
	if got := allowed(Limits{CPUCores: 1}); len(got) != 1 {
		t.Error("one core", got)
	}
	if got := allowed(Limits{}); !slices.Equal(got, host) {
		t.Error("no limit", got, host)
	}

	limits := Limits{MemoryBytes: 64 * mib}
	group, err := limits.prepare()
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir(), Limits: limits})
	if err != nil {
		// Without a writable cgroup the command does not run.
		if _, err := exec1(environment, shellOp("printf reached")); err == nil || !strings.Contains(err.Error(), "memory limit") {
			t.Fatal(err)
		}
		t.Log("no cgroup:", err)
		return
	}
	group.close()
	output, err := exec1(environment, shellOp(`x=$(head -c 200000000 /dev/zero | tr "\0" a); printf "%s" "${#x}"`))
	if err == nil && output.ExitCode == 0 && strings.Contains(output.Stdout, "200000000") {
		t.Error("the allocation was not stopped")
	}
	environment = hostEnvironment(t, Profile{Workspace: t.TempDir(), Limits: Limits{MemoryBytes: 256 * mib}})
	said(t, environment, "printf ok", "ok")
	if got := sh(t, environment, "cat /proc/self/cgroup").Stdout; !strings.Contains(got, "spore-") {
		t.Error(got)
	}
}
