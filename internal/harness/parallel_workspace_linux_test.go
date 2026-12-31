//go:build linux

package harness

import (
	"bytes"
	"context"
	"errors"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type parallelEnvironment struct {
	jobEnvironment
	root     string
	isolated bool
	bind     string
	stops    atomic.Int32
	failStop atomic.Bool
}

func (e *parallelEnvironment) Workspace() string { return e.root }
func (e *parallelEnvironment) Isolation() sandbox.Isolation {
	return sandbox.Isolation{Backend: "fixture", Filesystem: e.isolated}
}
func (e *parallelEnvironment) Shutdown() error {
	e.stops.Add(1)
	if e.failStop.Load() {
		return errors.New("fixture cleanup failure")
	}
	return nil
}
func (e *parallelEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Command != "bind" {
		return e.jobEnvironment.Execute(ctx, operation)
	}
	listener, err := net.Listen("tcp", e.bind)
	if err != nil {
		return sandbox.Output{ExitCode: 1, Stderr: "fixture port occupied"}, nil
	}
	return sandbox.Output{}, listener.Close()
}

type parallelFixture struct {
	spec  ParallelWorkspace
	env   *parallelEnvironment
	state string
}

func parallelGit(t *testing.T, root string, args ...string) []byte {
	t.Helper()
	command := exec.CommandContext(t.Context(), "git", append([]string{"--no-optional-locks", "-c", "core.fsmonitor=false", "-C", root}, args...)...)
	for _, entry := range os.Environ() {
		if !strings.HasPrefix(entry, "GIT_") {
			command.Env = append(command.Env, entry)
		}
	}
	command.Env = append(command.Env, "GIT_OPTIONAL_LOCKS=0", "GIT_TERMINAL_PROMPT=0", "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull)
	out, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("fixture git %v: %v", args, err)
	}
	return out
}

func newParallelFixture(t *testing.T) parallelFixture {
	t.Helper()
	operator, target := t.TempDir(), t.TempDir()
	parallelGit(t, operator, "init", "-q")
	parallelGit(t, target, "init", "-q")
	if err := os.WriteFile(filepath.Join(target, "source.txt"), []byte("baseline"), 0o600); err != nil {
		t.Fatal(err)
	}
	return parallelFixture{spec: ParallelWorkspace{Operator: operator, Target: target, RequiredFiles: map[string][]byte{"source.txt": []byte("baseline")}}, env: &parallelEnvironment{root: target, isolated: true}, state: t.TempDir()}
}

func (f parallelFixture) open(t *testing.T) *ParallelJobs {
	t.Helper()
	jobs, err := OpenParallelJobs(t.Context(), f.state, "session", f.spec, f.env)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := jobs.Shutdown(); err != nil {
			t.Error(err)
		}
	})
	return jobs
}

func TestParallelWorkspaceE1DirtyOperatorPreserved(t *testing.T) {
	f := newParallelFixture(t)
	path := filepath.Join(f.spec.Operator, "operator.txt")
	if err := os.WriteFile(path, []byte("indexed fixture"), 0o600); err != nil {
		t.Fatal(err)
	}
	parallelGit(t, f.spec.Operator, "add", "operator.txt")
	if err := os.WriteFile(path, []byte("uncommitted fixture"), 0o600); err != nil {
		t.Fatal(err)
	}
	snapshot := func() [][]byte {
		t.Helper()
		values := [][]byte{parallelGit(t, f.spec.Operator, "status", "--porcelain=v1")}
		for _, name := range []string{"operator.txt", ".git/index", ".git/HEAD"} {
			value, err := os.ReadFile(filepath.Join(f.spec.Operator, name))
			if err != nil {
				t.Fatal(err)
			}
			values = append(values, value)
		}
		return values
	}
	before := snapshot()
	jobs := f.open(t)
	if _, err := jobs.Start("session", "fixture", "ok", 1000, nil); err != nil {
		t.Fatal(err)
	}
	if result := settle(t, jobs.Jobs, "fixture"); result.Status != protocol.JobSucceeded {
		t.Fatal(result)
	}
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	for index, value := range snapshot() {
		if !bytes.Equal(value, before[index]) {
			t.Fatal("operator file or Git state changed", index)
		}
	}
	if _, err := os.Stat(filepath.Join(f.spec.Operator, ".agent-work")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("operator reservation was created", err)
	}
}

func TestParallelWorkspaceE2RejectsMissingOrUnsafeTargets(t *testing.T) {
	for _, name := range []string{"missing operator", "missing target", "absent target", "same target", "ancestor target", "operator alias", "subdirectory", "not a repo", "wrong environment", "no isolation", "missing context", "cancelled context", "missing state", "operator state", "operator artifacts", "state alias"} {
		t.Run(name, func(t *testing.T) {
			f := newParallelFixture(t)
			ctx := t.Context()
			switch name {
			case "missing operator":
				f.spec.Operator = ""
			case "missing target":
				f.spec.Target = ""
			case "absent target":
				f.spec.Target = filepath.Join(f.spec.Target, "absent")
			case "ancestor target":
				f.spec.Target = t.TempDir()
				parallelGit(t, f.spec.Target, "init", "-q")
				f.spec.Operator = filepath.Join(f.spec.Target, "operator")
				if err := os.Mkdir(f.spec.Operator, 0o700); err != nil {
					t.Fatal(err)
				}
				f.env.root = f.spec.Target
				f.spec.RequiredFiles = nil
			case "same target":
				f.spec.Target = f.spec.Operator
				f.env.root = f.spec.Operator
			case "operator alias":
				alias := filepath.Join(t.TempDir(), "alias")
				if err := os.Symlink(f.spec.Operator, alias); err != nil {
					t.Fatal(err)
				}
				f.spec.Target = alias
				f.env.root = alias
			case "subdirectory":
				f.spec.Target = filepath.Join(f.spec.Operator, "nested")
				if err := os.Mkdir(f.spec.Target, 0o700); err != nil {
					t.Fatal(err)
				}
				f.env.root = f.spec.Target
			case "not a repo":
				f.spec.Target = t.TempDir()
				f.env.root = f.spec.Target
			case "wrong environment":
				f.env.root = f.spec.Operator
			case "no isolation":
				f.env.isolated = false
			case "missing context":
				ctx = nil
			case "cancelled context":
				var cancel context.CancelFunc
				ctx, cancel = context.WithCancel(ctx)
				cancel()
			case "missing state":
				f.state = ""
			case "operator state":
				f.state = filepath.Join(f.spec.Operator, "state")
			case "operator artifacts":
				f.env.CaptureHost = f.spec.Operator
			case "state alias":
				alias := filepath.Join(t.TempDir(), "alias")
				if err := os.Symlink(f.spec.Operator, alias); err != nil {
					t.Fatal(err)
				}
				f.state = filepath.Join(alias, "state")
			}
			if jobs, err := OpenParallelJobs(ctx, f.state, "session", f.spec, f.env); err == nil || jobs != nil {
				t.Fatal("unsafe setup accepted")
			}
			if f.env.stops.Load() != 0 || f.env.started.Load() != 0 {
				t.Fatal("failed setup took environment ownership")
			}
		})
	}
}

func TestParallelWorkspaceE3OccupiedReservationPreservesFiles(t *testing.T) {
	for _, name := range []string{"directory occupied by file", "public directory", "symlink lock", "hardlink lock", "public lock"} {
		t.Run(name, func(t *testing.T) {
			f := newParallelFixture(t)
			directory := filepath.Join(f.spec.Target, ".agent-work")
			protected := filepath.Join(f.spec.Target, "source.txt")
			if name == "directory occupied by file" {
				if err := os.WriteFile(directory, []byte("unrelated"), 0o600); err != nil {
					t.Fatal(err)
				}
			} else {
				if err := os.Mkdir(directory, 0o700); err != nil {
					t.Fatal(err)
				}
				lock := filepath.Join(directory, "parallel-workspace.lock")
				var err error
				switch name {
				case "public directory":
					err = os.Chmod(directory, 0o755)
				case "symlink lock":
					err = os.Symlink(protected, lock)
				case "hardlink lock":
					err = os.Link(protected, lock)
				case "public lock":
					err = os.WriteFile(lock, []byte("unrelated"), 0o644)
				}
				if err != nil {
					t.Fatal(err)
				}
			}
			before, err := os.Lstat(directory)
			if err != nil {
				t.Fatal(err)
			}
			if jobs, err := OpenParallelJobs(t.Context(), f.state, "session", f.spec, f.env); err == nil || jobs != nil {
				t.Fatal("occupied or unsafe resource accepted")
			}
			after, err := os.Lstat(directory)
			if err != nil || !os.SameFile(before, after) || before.Mode() != after.Mode() {
				t.Fatal("existing reservation resource changed", err)
			}
			data, err := os.ReadFile(protected)
			if err != nil || string(data) != "baseline" {
				t.Fatal("unrelated source changed", err)
			}
		})
	}
}

func TestParallelWorkspaceE3OccupiedPortPreservesOwner(t *testing.T) {
	owner, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, owner)
	f := newParallelFixture(t)
	f.env.bind = owner.Addr().String()
	jobs := f.open(t)
	if _, err := jobs.Start("session", "bind", "bind", 1000, nil); err != nil {
		t.Fatal(err)
	}
	if summary := settle(t, jobs.Jobs, "bind"); summary.Status != protocol.JobFailed {
		t.Fatal(summary)
	}
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if replacement, err := net.Listen("tcp", owner.Addr().String()); err == nil {
		testutil.Close(t, replacement)
		t.Fatal("the original port owner was stopped")
	}
}

func TestParallelWorkspaceE4CleanupLeavesOtherJobsRunning(t *testing.T) {
	for _, command := range []string{"fail", "deadline", "wait"} {
		t.Run(command, func(t *testing.T) {
			other := openTestJobs(t, t.TempDir(), &jobEnvironment{})
			if _, err := other.StartService("session", "unrelated", "wait"); err != nil {
				t.Fatal(err)
			}
			f := newParallelFixture(t)
			jobs := f.open(t)
			if _, err := jobs.Start("session", "owned", command, 1000, nil); err != nil {
				t.Fatal(err)
			}
			if command == "wait" {
				if _, err := jobs.Cancel("session", "owned"); err != nil {
					t.Fatal(err)
				}
			}
			expected := map[string]protocol.JobStatus{"fail": protocol.JobFailed, "deadline": protocol.JobTimedOut, "wait": protocol.JobCancelled}[command]
			if summary := settle(t, jobs.Jobs, "owned"); summary.Status != expected {
				t.Fatal(summary)
			}
			if err := jobs.Shutdown(); err != nil {
				t.Fatal(err)
			}
			if err := jobs.Shutdown(); err != nil || f.env.stops.Load() != 1 {
				t.Fatal("cleanup was not idempotent", err)
			}
			list, err := other.List("session")
			if err != nil || len(list) != 1 || !liveJob(list[0].Status) {
				t.Fatal("another owner's service was stopped", err)
			}
		})
	}
}

func TestParallelWorkspaceE5ConcurrentOwnersAndAliases(t *testing.T) {
	f := newParallelFixture(t)
	alias := filepath.Join(t.TempDir(), "alias")
	if err := os.Symlink(f.spec.Target, alias); err != nil {
		t.Fatal(err)
	}
	start := make(chan struct{})
	type result struct {
		jobs *ParallelJobs
		err  error
	}
	results := make(chan result, 8)
	var workers sync.WaitGroup
	for index := range 8 {
		state := t.TempDir()
		workers.Go(func() {
			<-start
			spec := f.spec
			if index%2 == 1 {
				spec.Target = alias
			}
			env := &parallelEnvironment{root: spec.Target, isolated: true}
			jobs, err := OpenParallelJobs(t.Context(), state, "session", spec, env)
			results <- result{jobs, err}
		})
	}
	close(start)
	workers.Wait()
	close(results)
	var winner *ParallelJobs
	for result := range results {
		if result.err == nil {
			if winner != nil {
				testutil.Check(t, result.jobs.Shutdown())
				t.Fatal("two owners acquired one workspace")
			}
			winner = result.jobs
		} else if !strings.Contains(result.err.Error(), "busy") {
			t.Fatal(result.err)
		}
	}
	if winner == nil {
		t.Fatal("no owner acquired the workspace")
	}
	defer testutil.Call(t, winner.Shutdown)
	lockPath := filepath.Join(f.spec.Target, ".agent-work", "parallel-workspace.lock")
	before, err := os.Stat(lockPath)
	if err != nil {
		t.Fatal(err)
	}
	if err := winner.Shutdown(); err != nil {
		t.Fatal(err)
	}
	next := f.open(t)
	after, err := os.Stat(lockPath)
	if err != nil || !os.SameFile(before, after) {
		t.Fatal("lock inode was replaced", err)
	}
	if err := next.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestParallelWorkspaceE6BaselineSizeLimit(t *testing.T) {
	root := t.TempDir()
	for _, size := range []int{maxParallelBaselineBytes, maxParallelBaselineBytes + 1} {
		data := make([]byte, size)
		if err := os.WriteFile(filepath.Join(root, "source"), data, 0o600); err != nil {
			t.Fatal(err)
		}
		err := checkParallelBaseline(root, map[string][]byte{"source": data})
		if (err == nil) != (size == maxParallelBaselineBytes) {
			t.Fatal("baseline byte limit", size, err)
		}
	}
}

func TestParallelWorkspaceE7SourceBaselineCases(t *testing.T) {
	for _, name := range []string{"nil requirements", "empty requirements", "empty file", "missing empty file", "changed file", "missing file", "escaped name", "escaped symlink", "directory", "fifo"} {
		t.Run(name, func(t *testing.T) {
			f := newParallelFixture(t)
			accept := false
			switch name {
			case "nil requirements":
				f.spec.RequiredFiles = nil
				accept = true
			case "empty requirements":
				f.spec.RequiredFiles = map[string][]byte{}
				accept = true
			case "empty file":
				if err := os.WriteFile(filepath.Join(f.spec.Target, "empty"), nil, 0o600); err != nil {
					t.Fatal(err)
				}
				f.spec.RequiredFiles = map[string][]byte{"empty": nil}
				accept = true
			case "missing empty file":
				f.spec.RequiredFiles = map[string][]byte{"missing": nil}
			case "changed file":
				f.spec.RequiredFiles["source.txt"] = []byte("required uncommitted fixture")
			case "missing file":
				f.spec.RequiredFiles = map[string][]byte{"missing": []byte("fixture")}
			case "escaped name":
				f.spec.RequiredFiles = map[string][]byte{"../outside": nil}
			case "escaped symlink":
				if err := os.WriteFile(filepath.Join(f.spec.Operator, "operator.txt"), nil, 0o600); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(f.spec.Operator, filepath.Join(f.spec.Target, "outside")); err != nil {
					t.Fatal(err)
				}
				f.spec.RequiredFiles = map[string][]byte{"outside/operator.txt": nil}
			case "directory":
				f.spec.RequiredFiles = map[string][]byte{".": nil}
			case "fifo":
				if err := syscall.Mkfifo(filepath.Join(f.spec.Target, "pipe"), 0o600); err != nil {
					t.Fatal(err)
				}
				f.spec.RequiredFiles = map[string][]byte{"pipe": nil}
			}
			jobs, err := OpenParallelJobs(t.Context(), f.state, "session", f.spec, f.env)
			if accept {
				if err != nil {
					t.Fatal(err)
				}
				if err := jobs.Shutdown(); err != nil {
					t.Fatal(err)
				}
			} else if err == nil || jobs != nil {
				t.Fatal("invalid source baseline accepted")
			}
			data, err := os.ReadFile(filepath.Join(f.spec.Target, "source.txt"))
			if err != nil || string(data) != "baseline" {
				t.Fatal("preflight changed target source", err)
			}
		})
	}
}

func TestParallelWorkspaceFailedOpenReleasesReservation(t *testing.T) {
	f := newParallelFixture(t)
	if jobs, err := OpenParallelJobs(t.Context(), f.state, "invalid session", f.spec, f.env); err == nil || jobs != nil {
		t.Fatal("invalid session accepted")
	}
	if f.env.stops.Load() != 0 {
		t.Fatal("failed open stopped the caller's environment")
	}
	f.open(t)
}

func TestParallelWorkspaceFailedCleanupRetainsReservation(t *testing.T) {
	f := newParallelFixture(t)
	jobs := f.open(t)
	f.env.failStop.Store(true)
	if err := jobs.Shutdown(); err == nil {
		t.Fatal("cleanup failure was hidden")
	}
	if other, err := OpenParallelJobs(t.Context(), t.TempDir(), "session", f.spec, &parallelEnvironment{root: f.spec.Target, isolated: true}); err == nil || other != nil || !strings.Contains(err.Error(), "busy") {
		t.Fatal("workspace released before cleanup")
	}
	f.env.failStop.Store(false)
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	f.open(t)
}

func TestParallelWorkspaceMissingEnvironments(t *testing.T) {
	f := newParallelFixture(t)
	for _, env := range []sandbox.Environment{nil, (*parallelEnvironment)(nil)} {
		if jobs, err := OpenParallelJobs(t.Context(), f.state, "session", f.spec, env); err == nil || jobs != nil {
			t.Fatal("missing environment accepted")
		}
	}
}
