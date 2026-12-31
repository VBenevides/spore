package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type workerTestSession struct {
	runtime sandbox.Runtime
	stopped atomic.Bool
	runs    atomic.Int32
	started chan struct{}
}

func (s *workerTestSession) Runtime() sandbox.Runtime { return s.runtime }
func (s *workerTestSession) Shutdown()                { s.stopped.Store(true) }
func (s *workerTestSession) Run(ctx context.Context, code string, _ uint64) (sandbox.Output, error) {
	if s.stopped.Load() {
		return sandbox.Output{}, &sandbox.Error{Kind: sandbox.KindFailed, Message: "stopped"}
	}
	count := s.runs.Add(1)
	if code == "block" {
		s.started <- struct{}{}
		<-ctx.Done()
		return sandbox.Output{}, sandbox.ErrCancelled
	}
	return sandbox.Output{Stdout: strconv.Itoa(int(count))}, nil
}

type workerTestEnvironment struct {
	*sandbox.FakeEnvironment
	mu       sync.Mutex
	sessions []*workerTestSession
}

func (e *workerTestEnvironment) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	session := &workerTestSession{runtime: runtime, started: make(chan struct{}, 1)}
	e.mu.Lock()
	e.sessions = append(e.sessions, session)
	e.mu.Unlock()
	return session, nil
}
func newWorkerTestEnvironment() *workerTestEnvironment {
	return &workerTestEnvironment{FakeEnvironment: &sandbox.FakeEnvironment{}}
}
func TestWorkersLazyPersistenceLimitsAndReset(t *testing.T) {
	environment := newWorkerTestEnvironment()
	baseline := runtime.NumGoroutine()
	workers := NewWorkers(environment)
	defer workers.Shutdown()
	if runtime.NumGoroutine() > baseline || len(environment.sessions) != 0 {
		t.Fatal("workers started at construction")
	}
	for i := 1; i <= 2; i++ {
		result, err := workers.Run(context.Background(), "main", sandbox.RuntimePython, "code", 1000)
		if err != nil {
			t.Fatal(err)
		}
		value, _ := parseObject(result)
		if stdout, _ := objectString(value, "stdout"); stdout != strconv.Itoa(i) {
			t.Fatal("runtime state not retained")
		}
	}
	if len(environment.sessions) != 1 {
		t.Fatal("runtime started twice")
	}
	if _, err := workers.Run(context.Background(), "main", sandbox.RuntimeShell, "code", 1000); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("runtime identity changed")
	}
	for i := 1; i < MaxCodeWorkers; i++ {
		if _, err := workers.Run(context.Background(), fmt.Sprint("w", i), sandbox.RuntimeShell, "code", 1000); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := workers.Run(context.Background(), "ninth", sandbox.RuntimeShell, "code", 1000); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("worker limit not enforced")
	}
	if err := workers.Reset("main"); err != nil {
		t.Fatal(err)
	}
	if !environment.sessions[0].stopped.Load() {
		t.Fatal("reset did not stop runtime")
	}
	if _, err := workers.Run(context.Background(), "main", sandbox.RuntimeShell, "code", 1000); err != nil {
		t.Fatal(err)
	}
	workers.Shutdown()
	for _, session := range environment.sessions {
		if !session.stopped.Load() {
			t.Fatal("shutdown leaked a runtime")
		}
	}
	if !jsonEqual(workers.Status("main"), jsontext.Value(`{"worker":"main","runtime":null,"live":false}`)) {
		t.Fatal("shutdown kept live entries")
	}
}
func TestWorkersCancelAndResetActiveRuntime(t *testing.T) {
	for _, action := range []string{"cancel", "reset", "shutdown"} {
		t.Run(action, func(t *testing.T) {
			environment := newWorkerTestEnvironment()
			workers := NewWorkers(environment)
			defer workers.Shutdown()
			// Start the runtime once, then synchronize an active request with its fixture.
			if _, err := workers.Run(context.Background(), "main", sandbox.RuntimeShell, "code", 1000); err != nil {
				t.Fatal(err)
			}
			session := environment.sessions[0]
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			done := make(chan error, 1)
			go func() { _, err := workers.Run(ctx, "main", sandbox.RuntimeShell, "block", 1000); done <- err }()
			select {
			case <-session.started:
			case <-time.After(time.Second):
				t.Fatal("request did not start")
			}
			switch action {
			case "cancel":
				cancel()
			case "reset":
				testutil.Check(t, workers.Reset("main"))
			case "shutdown":
				workers.Shutdown()
			}
			select {
			case err := <-done:
				if !errors.Is(err, sandbox.ErrCancelled) {
					t.Fatal(err)
				}
			case <-time.After(time.Second):
				t.Fatal("runtime did not stop")
			}
			if !session.stopped.Load() {
				t.Fatal("cancellation did not shut down runtime")
			}
		})
	}
}
func TestCodeWorkerRejectsInvalidRequestsBeforeStarting(t *testing.T) {
	environment := newWorkerTestEnvironment()
	workers := NewWorkers(environment)
	defer workers.Shutdown()
	tool := NewCodeWorker(workers)
	for _, args := range []string{`{}`, `{"action":"unknown"}`, `{"action":"run","code":""}`, `{"action":"run","runtime":"node","code":"code"}`, `{"action":"run","worker":"UPPER","code":"code"}`, `{"action":"run","code":"code","timeout_ms":0}`, `{"action":"run","code":"code","timeout_ms":60001}`, `{"action":"run","code":"code","authority":true}`} {
		if _, err := tool.Execute(context.Background(), jsontext.Value(args), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal("invalid arguments accepted", args, err)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := tool.Execute(ctx, jsontext.Value(`{"action":"run","code":"code"}`), nil); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatal(err)
	}
	if len(environment.sessions) != 0 {
		t.Fatal("invalid requests started a runtime")
	}
	if _, err := tool.Execute(context.Background(), jsontext.Value(`{"action":"status"}`), nil); err != nil {
		t.Fatal(err)
	}
	if tool.ReadOnly() {
		t.Fatal("code worker advertised read-only authority")
	}
	if _, err := tool.Execute(context.Background(), jsontext.Value(`{"action":"run","code":"code"}`), nil); err != nil {
		t.Fatal(err)
	}
	if len(environment.sessions) != 1 || environment.sessions[0].runtime != sandbox.RuntimePython {
		t.Fatal("worker defaults changed")
	}
}
func TestCodeWorkerRealPersistentShell(t *testing.T) {
	worker := os.Getenv("SPORE_GO_WORKER")
	if worker == "" {
		t.Skip("set SPORE_GO_WORKER to the Go worker binary")
	}
	root := t.TempDir()
	workspace := filepath.Join(root, "work")
	scratch := filepath.Join(root, "scratch")
	home := filepath.Join(root, "home")
	for _, directory := range []string{workspace, scratch, home} {
		if err := os.MkdirAll(directory, 0700); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("HOME", home)
	backend, err := sandbox.SelectBackendWithWorker("bubblewrap", worker)
	if err != nil {
		t.Fatal(err)
	}
	environment, err := backend.Create(context.Background(), sandbox.Profile{Workspace: workspace, Scratch: scratch})
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, environment.Shutdown)
	workers := NewWorkers(environment)
	defer workers.Shutdown()
	if _, err := workers.Run(context.Background(), "main", sandbox.RuntimeShell, "x=42", 1000); err != nil {
		t.Fatal(err)
	}
	output, err := workers.Run(context.Background(), "main", sandbox.RuntimeShell, "echo $x", 1000)
	if err != nil {
		t.Fatal(err)
	}
	value, _ := parseObject(output)
	if text, _ := objectString(value, "stdout"); text != "42\n" {
		t.Fatal("real shell did not retain state", string(output))
	}
	if err := workers.Reset("main"); err != nil {
		t.Fatal(err)
	}
	output, err = workers.Run(context.Background(), "main", sandbox.RuntimeShell, "echo ${x-unset}", 1000)
	if err != nil {
		t.Fatal(err)
	}
	value, _ = parseObject(output)
	if text, _ := objectString(value, "stdout"); text != "unset\n" {
		t.Fatal("reset retained shell state")
	}
}
