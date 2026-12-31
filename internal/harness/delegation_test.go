package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// fixtureBackend records the workspace of every environment it creates and
// reports full isolation. It is a test fixture, not evidence of real isolation.
type fixtureBackend struct {
	mu     sync.Mutex
	paths  []string
	closed atomic.Int64
}

func (b *fixtureBackend) Name() string { return "fixture" }

func (b *fixtureBackend) Create(ctx context.Context, profile sandbox.Profile) (sandbox.Environment, error) {
	b.mu.Lock()
	b.paths = append(b.paths, profile.Workspace)
	b.mu.Unlock()
	inner, err := (&sandbox.DirectBackend{}).Create(ctx, profile)
	if err != nil {
		return nil, err
	}
	return &fixtureEnvironment{Environment: inner, backend: b}, nil
}

type fixtureEnvironment struct {
	sandbox.Environment
	backend *fixtureBackend
}

func (e *fixtureEnvironment) Isolation() sandbox.Isolation {
	return sandbox.Isolation{Backend: "fixture", Filesystem: true, Network: true}
}

func (e *fixtureEnvironment) Shutdown() error {
	e.backend.closed.Add(1)
	return e.Environment.Shutdown()
}

type delegationModel struct {
	mu       sync.Mutex
	requests []models.Request
}

func (m *delegationModel) Model() models.ModelInfo { return models.ScriptedModel() }
func (m *delegationModel) SupportsImages() bool    { return true }
func (m *delegationModel) WithoutReasoning() models.Provider {
	return nil
}

func (m *delegationModel) snapshot() []models.Request {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := make([]models.Request, len(m.requests))
	copy(out, m.requests)
	return out
}

func (m *delegationModel) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	m.mu.Lock()
	m.requests = append(m.requests, request)
	m.mu.Unlock()
	task := request.Messages[0].Text
	if task == "hold" {
		<-ctx.Done()
		return models.Reply{}, models.ErrCancelled
	}
	if task == "fail" {
		return models.Reply{}, models.ProviderError("fixture failed")
	}
	writeTask, afterWrite, _ := strings.Cut(task, " then ")
	hasTool := false
	for _, message := range request.Messages {
		if message.Role == "tool" {
			hasTool = true
		}
	}
	if hasTool {
		switch afterWrite {
		case "hold":
			<-ctx.Done()
			return models.Reply{}, models.ErrCancelled
		case "fail":
			return models.Reply{}, models.ProviderError("fixture failed after write")
		}
	}
	if !hasTool && strings.HasPrefix(writeTask, "write ") {
		path := strings.TrimPrefix(writeTask, "write ")
		arguments, err := protocol.Encode(map[string]any{"path": path, "content": "child output"})
		if err != nil {
			return models.Reply{}, err
		}
		_ = models.Send(ctx, events, models.FirstResponseEvent{})
		return models.Reply{ToolCalls: []models.ToolCall{{ID: "write-1", Name: "write", Arguments: jsontext.Value(arguments)}}}, nil
	}
	_ = models.Send(ctx, events, models.FirstResponseEvent{})
	return models.Reply{Text: "verified task: " + task}, nil
}

type delegationFixture struct {
	root      string
	config    Config
	pool      *DelegationPool
	model     *delegationModel
	backend   *fixtureBackend
	workspace string
}

func newDelegationFixture(t *testing.T, maxSubagents uint64, mode policy.Mode) *delegationFixture {
	t.Helper()
	root := t.TempDir()
	workspace := filepath.Join(root, "work")
	if err := os.MkdirAll(filepath.Join(workspace, "deep", "nested"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "base.txt"), []byte("base"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "deep", "nested", "source.txt"), []byte("nested source"), 0o600); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace = workspace
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "bubblewrap"
	config.DelegationEnabled = true
	config.MaxSubagents = maxSubagents
	config.Mode = mode
	config.Tools = []string{"read", "write"}
	config.ProviderRetries = 0
	config.PermissionMode = nil
	model := &delegationModel{}
	backend := &fixtureBackend{}
	pool, err := NewDelegationPool(config, backend, model, "parent-session")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Call(t, pool.Shutdown) })
	return &delegationFixture{root, config, pool, model, backend, workspace}
}

func terminalEvents(t *testing.T, pool *DelegationPool, count int) []DelegationEvent {
	t.Helper()
	var events []DelegationEvent
	deadline := time.Now().Add(10 * time.Second)
	for len(events) < count {
		if time.Now().After(deadline) {
			t.Fatalf("want %d terminal events, got %d: %#v", count, len(events), events)
		}
		batch, err := pool.Wait(context.Background(), 1000)
		if err != nil {
			t.Fatal(err)
		}
		events = append(events, batch...)
	}
	return events
}

func encodedValue(t *testing.T, value any) map[string]any {
	t.Helper()
	data, err := protocol.Encode(value)
	if err != nil {
		t.Fatal(err)
	}
	var out map[string]any
	if err := json.Unmarshal(data, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func TestDelegationIsolatedChildrenApplyExplicitly(t *testing.T) {
	f := newDelegationFixture(t, 2, policy.ModeExec)
	first, err := f.pool.SpawnIsolated(context.Background(), "write first.txt")
	if err != nil {
		t.Fatal(err)
	}
	second, err := f.pool.SpawnIsolated(context.Background(), "write second.txt")
	if err != nil {
		t.Fatal(err)
	}
	events := terminalEvents(t, f.pool, 2)
	for _, event := range events {
		if event.Status != "completed" {
			t.Fatalf("event failed: %#v", event)
		}
		if event.Workspace == nil || *event.Workspace == f.workspace {
			t.Fatalf("isolated child has no private workspace: %#v", event)
		}
		if _, err := os.Stat(event.Evidence); err != nil {
			t.Fatal(err)
		}
		if _, err := os.Stat(replaceExtension(event.Evidence, "jsonl")); err != nil {
			t.Fatal(err)
		}
		if _, err := os.Stat(filepath.Join(*event.Workspace, "deep", "nested", "source.txt")); err != nil {
			t.Fatal(err)
		}
	}
	if events[0].Evidence == events[1].Evidence {
		t.Fatal("children share evidence")
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "first.txt")); err == nil {
		t.Fatal("isolated edit reached the parent before apply")
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "second.txt")); err == nil {
		t.Fatal("isolated edit reached the parent before apply")
	}
	// Each child starts from its own fresh context and without delegate.
	initial := 0
	for _, request := range f.model.snapshot() {
		if len(request.Messages) != 1 {
			continue
		}
		initial++
		if request.Messages[0].Role != "user" {
			t.Fatal(request.Messages[0].Role)
		}
		if !strings.Contains(request.System, "delegated child agent") {
			t.Fatal("child prompt lacks child directives")
		}
		if strings.Contains(request.System, "You are the orchestrator") {
			t.Fatal("child received orchestrator prompt")
		}
		for _, tool := range request.Tools {
			if tool.Name == "delegate" {
				t.Fatal("child can delegate")
			}
		}
	}
	if initial != 2 {
		t.Fatalf("want two fresh contexts, got %d", initial)
	}
	if _, err := f.pool.Apply(first); err == nil || !strings.Contains(err.Error(), "inspect delegated changes") {
		t.Fatalf("apply before inspect: %v", err)
	}
	inspected, err := f.pool.Inspect(first)
	if err != nil {
		t.Fatal(err)
	}
	value := encodedValue(t, inspected)
	changes, ok := value["changes"].([]any)
	if !ok || len(changes) != 1 {
		t.Fatalf("changes: %#v", value["changes"])
	}
	read, err := f.pool.Read(first, "first.txt")
	if err != nil {
		t.Fatal(err)
	}
	value = encodedValue(t, read)
	if value["content"] != "child output" {
		t.Fatalf("content: %#v", value["content"])
	}
	if _, err := f.pool.Read(first, "../base.txt"); err == nil {
		t.Fatal("read escaped the child workspace")
	}
	if _, err := f.pool.Read(first, "base.txt"); err == nil {
		t.Fatal("read an unchanged file")
	}
	copyRoot := ""
	for _, event := range events {
		if event.ID == first {
			copyRoot = *event.Workspace
		}
	}
	if err := os.WriteFile(filepath.Join(copyRoot, "first.txt"), []byte("changed after inspection"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Apply(first); err == nil || !strings.Contains(err.Error(), "differ from inspection") {
		t.Fatalf("apply after change: %v", err)
	}
	if err := os.WriteFile(filepath.Join(copyRoot, "first.txt"), []byte("child output"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Apply(first); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(f.workspace, "first.txt"))
	if err != nil || string(data) != "child output" {
		t.Fatal(string(data), err)
	}
	if _, err := f.pool.Apply(first); err == nil || !strings.Contains(err.Error(), "already been applied") {
		t.Fatalf("repeat apply: %v", err)
	}
	if err := f.pool.Discard(second); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "second.txt")); err == nil {
		t.Fatal("discarded child reached the parent")
	}
	// Both children and the fixture cleanup shut their environments down once.
	if err := f.pool.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if got := f.backend.closed.Load(); got != 2 {
		t.Fatalf("want 2 closed environments, got %d", got)
	}
}

func TestDelegationSharedChildrenEditParent(t *testing.T) {
	f := newDelegationFixture(t, 2, policy.ModeExec)
	first, err := f.pool.Spawn(context.Background(), "write shared-first.txt")
	if err != nil {
		t.Fatal(err)
	}
	second, err := f.pool.Spawn(context.Background(), "write shared-second.txt")
	if err != nil {
		t.Fatal(err)
	}
	events := terminalEvents(t, f.pool, 2)
	for _, event := range events {
		if event.Status != "completed" || event.Isolated || event.Workspace == nil || *event.Workspace != f.workspace {
			t.Fatalf("shared event: %#v", event)
		}
		data, err := os.ReadFile(event.Evidence)
		if err != nil {
			t.Fatal(err)
		}
		var durable map[string]any
		if err := json.Unmarshal(data, &durable); err != nil || durable["isolated"] != false {
			t.Fatalf("durable event: %s %v", data, err)
		}
		inspected, err := f.pool.Inspect(event.ID)
		if err != nil {
			t.Fatal(err)
		}
		value := encodedValue(t, inspected)
		if value["shared_workspace"] != true || value["changes"] != nil ||
			!strings.Contains(fmt.Sprint(value["note"]), "not tracked per agent") {
			t.Fatalf("shared inspect: %#v", value)
		}
		if _, err := f.pool.Apply(event.ID); err == nil || !strings.Contains(err.Error(), "already in place") {
			t.Fatalf("shared apply: %v", err)
		}
		if _, err := f.pool.Read(event.ID, "base.txt"); err == nil || !strings.Contains(err.Error(), "normal read tool") {
			t.Fatalf("shared read: %v", err)
		}
	}
	if events[0].Evidence == events[1].Evidence {
		t.Fatal("children share evidence")
	}
	if err := f.pool.Discard(first); err != nil {
		t.Fatal(err)
	}
	if err := f.pool.Discard(second); err != nil {
		t.Fatal(err)
	}
	if err := f.pool.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if f.backend.closed.Load() != 2 {
		t.Fatalf("environments closed: %d", f.backend.closed.Load())
	}
	for _, name := range []string{"shared-first.txt", "shared-second.txt"} {
		data, err := os.ReadFile(filepath.Join(f.workspace, name))
		if err != nil || string(data) != "child output" {
			t.Fatal(name, string(data), err)
		}
	}
	if _, err := os.Stat(filepath.Join(f.config.StateDir, "agents")); err == nil {
		t.Fatal("shared mode created an isolated copy")
	}
}

func TestDelegationSharedBypassesCopyLimits(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	for index := 0; index <= maxCopyFiles; index++ {
		name := filepath.Join(f.workspace, fmt.Sprintf("file-%d", index))
		if err := os.WriteFile(name, []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	tool := NewDelegate(f.pool)
	environment := &sandbox.FakeEnvironment{}
	ctx := context.Background()
	result, err := tool.Execute(ctx, jsontext.Value(`{"action":"spawn","task":"write shared.txt"}`), environment)
	if err != nil {
		t.Fatal(err)
	}
	var spawned map[string]any
	if err := json.Unmarshal([]byte(result), &spawned); err != nil || spawned["isolated"] != false {
		t.Fatal(result, err)
	}
	event := terminalEvents(t, f.pool, 1)[0]
	if event.Status != "completed" {
		t.Fatalf("shared child failed: %#v", event)
	}
	data, err := os.ReadFile(filepath.Join(f.workspace, "shared.txt"))
	if err != nil || string(data) != "child output" {
		t.Fatal(string(data), err)
	}
	if _, err := os.Stat(filepath.Join(f.config.StateDir, "agents")); err == nil {
		t.Fatal("shared mode created a copy")
	}
	// Explicit isolation still enforces the copy bound.
	result, err = tool.Execute(ctx, jsontext.Value(`{"action":"spawn","task":"done","isolated":true}`), environment)
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal([]byte(result), &spawned); err != nil || spawned["isolated"] != true {
		t.Fatal(result, err)
	}
	event = terminalEvents(t, f.pool, 1)[0]
	if event.Status != "failed" || !strings.Contains(*event.Error, "copy limits") {
		t.Fatalf("isolated child over limits: %#v", event)
	}
	inspected, err := f.pool.Inspect(event.ID)
	if err != nil {
		t.Fatal(err)
	}
	if encodedValue(t, inspected)["shared_workspace"] == true {
		t.Fatal("isolated child reported as shared")
	}
	if err := f.pool.Discard(event.ID); err != nil {
		t.Fatal(err)
	}
}

func TestDelegationFailureCancellationAndMode(t *testing.T) {
	for _, ending := range []string{"fail", "hold"} {
		t.Run(ending, func(t *testing.T) {
			f := newDelegationFixture(t, 1, policy.ModeExec)
			id, err := f.pool.Spawn(context.Background(), "write partial.txt then "+ending)
			if err != nil {
				t.Fatal(err)
			}
			if ending == "hold" {
				if !eventually(func() bool {
					for _, request := range f.model.snapshot() {
						for _, message := range request.Messages {
							if message.Role == "tool" {
								return true
							}
						}
					}
					return false
				}) {
					t.Fatal("child never ran its tool")
				}
				data, err := os.ReadFile(filepath.Join(f.workspace, "partial.txt"))
				if err != nil || string(data) != "child output" {
					t.Fatal(string(data), err)
				}
				if err := f.pool.Cancel(id); err != nil {
					t.Fatal(err)
				}
			}
			event := terminalEvents(t, f.pool, 1)[0]
			want := "failed"
			if ending == "hold" {
				want = "cancelled"
			}
			if event.Status != want {
				t.Fatalf("status %q, want %q: %#v", event.Status, want, event)
			}
			inspected, err := f.pool.Inspect(id)
			if err != nil || encodedValue(t, inspected)["shared_workspace"] != true {
				t.Fatal(inspected, err)
			}
			if _, err := f.pool.Apply(id); err == nil {
				t.Fatal("failed or cancelled shared work applied")
			}
			if err := f.pool.Discard(id); err != nil {
				t.Fatal(err)
			}
			if err := f.pool.Shutdown(); err != nil {
				t.Fatal(err)
			}
			data, err := os.ReadFile(filepath.Join(f.workspace, "partial.txt"))
			if err != nil || string(data) != "child output" {
				t.Fatal(string(data), err)
			}
		})
	}

	f := newDelegationFixture(t, 1, policy.ModeExec)
	f.pool.SetMode(policy.ModePlan)
	if _, err := f.pool.Spawn(context.Background(), "write forbidden.txt"); err != nil {
		t.Fatal(err)
	}
	event := terminalEvents(t, f.pool, 1)[0]
	if event.Status != "completed" {
		t.Fatalf("plan child: %#v", event)
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "forbidden.txt")); err == nil {
		t.Fatal("plan child wrote a file")
	}
	f.pool.SetMode(policy.ModeExec)
	if _, err := f.pool.Spawn(context.Background(), "write allowed.txt"); err != nil {
		t.Fatal(err)
	}
	event = terminalEvents(t, f.pool, 1)[0]
	if event.Status == "failed" {
		t.Fatalf("exec child: %#v", event)
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "allowed.txt")); err != nil {
		t.Fatal(err)
	}
}

func TestDelegationConflictAfterInspectionRefusesApply(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	id, err := f.pool.SpawnIsolated(context.Background(), "write base.txt")
	if err != nil {
		t.Fatal(err)
	}
	terminalEvents(t, f.pool, 1)
	if _, err := f.pool.Inspect(id); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(f.workspace, "base.txt"), []byte("parent changed"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Apply(id); err == nil {
		t.Fatal("conflicting apply succeeded")
	}
	data, err := os.ReadFile(filepath.Join(f.workspace, "base.txt"))
	if err != nil || string(data) != "parent changed" {
		t.Fatal(string(data), err)
	}
}

func TestDelegationAdmissionCancellationAndSessionChange(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	first, err := f.pool.Spawn(context.Background(), "hold")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Spawn(context.Background(), "another"); err == nil {
		t.Fatal("admitted a second child over the limit")
	}
	if err := f.pool.EnsureIdle(); err == nil {
		t.Fatal("pool reported idle while a child runs")
	}
	if _, err := f.pool.Inspect(first); err == nil {
		t.Fatal("inspected a running child")
	}
	if err := f.pool.Discard(first); err == nil {
		t.Fatal("discarded a running child")
	}
	if _, err := f.pool.Apply(first); err == nil {
		t.Fatal("applied a running child")
	}
	if err := f.pool.Cancel(first); err != nil {
		t.Fatal(err)
	}
	events := terminalEvents(t, f.pool, 1)
	if events[0].Status != "cancelled" {
		t.Fatalf("status: %#v", events[0])
	}
	if err := f.pool.EnsureIdle(); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Spawn(context.Background(), "hold"); err != nil {
		t.Fatal(err)
	}
	if err := f.pool.SelectSession("session-b"); err != nil {
		t.Fatal(err)
	}
	if len(f.pool.Status()) != 0 {
		t.Fatal("session change kept old records")
	}
	if _, err := f.pool.Inspect(first); err == nil {
		t.Fatal("session change kept old entries")
	}
	if events, err := f.pool.Wait(context.Background(), 0); err != nil || len(events) != 0 {
		t.Fatal(events, err)
	}
	next, err := f.pool.Spawn(context.Background(), "done")
	if err != nil {
		t.Fatal(err)
	}
	events = terminalEvents(t, f.pool, 1)
	if events[0].ID != next || events[0].Task != "done" || events[0].Started == 0 {
		t.Fatalf("next event: %#v", events[0])
	}
	if !strings.Contains(events[0].Evidence, "session-b") {
		t.Fatal(events[0].Evidence)
	}
	if err := f.pool.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestDelegationConcurrentCancellationDeliversEachEventOnce(t *testing.T) {
	f := newDelegationFixture(t, 2, policy.ModeExec)
	first, err := f.pool.Spawn(context.Background(), "hold")
	if err != nil {
		t.Fatal(err)
	}
	second, err := f.pool.Spawn(context.Background(), "hold")
	if err != nil {
		t.Fatal(err)
	}
	if !eventually(func() bool { return len(f.model.snapshot()) == 2 }) {
		t.Fatal("children did not both start")
	}
	if _, err := f.pool.Spawn(context.Background(), "third"); err == nil {
		t.Fatal("admitted a third child over the limit")
	}
	if err := f.pool.CancelAll(); err != nil {
		t.Fatal(err)
	}
	if first == second {
		t.Fatal("children share an id")
	}
	events := terminalEvents(t, f.pool, 2)
	for _, event := range events {
		if event.Status != "cancelled" {
			t.Fatalf("event: %#v", event)
		}
	}
	if events[0].ID == events[1].ID {
		t.Fatal("duplicate event")
	}
	if events, err := f.pool.Wait(context.Background(), 0); err != nil || len(events) != 0 {
		t.Fatal(events, err)
	}
}

func TestDelegationInvalidRequestsAndIsolationFailClosed(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	if _, err := f.pool.Spawn(context.Background(), ""); err == nil {
		t.Fatal("spawned an empty task")
	}
	if _, err := f.pool.Spawn(context.Background(), strings.Repeat("x", maxDelegationTask+1)); err == nil {
		t.Fatal("spawned an oversized task")
	}
	if _, err := f.pool.Wait(context.Background(), maxDelegationWait+1); err == nil {
		t.Fatal("accepted an oversized wait")
	}
	if err := f.pool.Cancel("missing"); err == nil {
		t.Fatal("cancelled a missing agent")
	}
	if err := f.pool.SelectSession("../escape"); err == nil {
		t.Fatal("accepted a bad session")
	}
	backend, err := sandbox.SelectBackend("none")
	if err != nil {
		t.Fatal(err)
	}
	config := f.config
	config.DelegationEnabled = false
	if _, err := NewDelegationPool(config, backend, f.model, "session"); err == nil {
		t.Fatal("built a disabled pool")
	}
	// An explicit none backend runs children directly in the shared workspace.
	config = f.config
	config.Backend = "none"
	direct, err := NewDelegationPool(config, backend, f.model, "session")
	if err != nil {
		t.Fatal(err)
	}
	child, err := direct.Spawn(context.Background(), "write direct.txt")
	if err != nil {
		t.Fatal(err)
	}
	event := terminalEvents(t, direct, 1)[0]
	if event.Status != "completed" || event.Isolated || event.Workspace == nil || *event.Workspace != config.Workspace {
		t.Fatalf("direct child: %#v", event)
	}
	inspected, err := direct.Inspect(child)
	if err != nil || encodedValue(t, inspected)["shared_workspace"] != true {
		t.Fatal(inspected, err)
	}
	if _, err := direct.Apply(child); err == nil || !strings.Contains(err.Error(), "already in place") {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(config.Workspace, "direct.txt"))
	if err != nil || string(data) != "child output" {
		t.Fatal(string(data), err)
	}
	if err := direct.Shutdown(); err != nil {
		t.Fatal(err)
	}
	// A sandboxed configuration backed by an unisolated runtime fails closed.
	config = f.config
	config.Backend = "bubblewrap"
	misreported, err := NewDelegationPool(config, backend, f.model, "session")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := misreported.Spawn(context.Background(), "done"); err != nil {
		t.Fatal(err)
	}
	event = terminalEvents(t, misreported, 1)[0]
	if event.Status != "failed" || !strings.Contains(*event.Error, "isolate the filesystem and network") {
		t.Fatalf("unisolated child: %#v", event)
	}
	if err := misreported.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if _, err := misreported.Spawn(context.Background(), "after shutdown"); err == nil {
		t.Fatal("spawned after shutdown")
	}
	if err := f.pool.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestDelegationRecordLimitAndFailedIntent(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	var first string
	for index := 0; index < maxDelegationRecords; index++ {
		id, err := f.pool.Spawn(context.Background(), "done")
		if err != nil {
			t.Fatalf("record %d: %v", index, err)
		}
		if index == 0 {
			first = id
		}
		terminalEvents(t, f.pool, 1)
	}
	if _, err := f.pool.Spawn(context.Background(), "overflow"); err == nil {
		t.Fatal("admitted beyond the record limit")
	}
	if err := f.pool.Discard(first); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Spawn(context.Background(), "replacement"); err != nil {
		t.Fatal(err)
	}
	terminalEvents(t, f.pool, 1)

	g := newDelegationFixture(t, 1, policy.ModeExec)
	if err := os.MkdirAll(g.config.StateDir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(g.config.StateDir, "delegation"), []byte("not a directory"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := g.pool.Spawn(context.Background(), "done"); err == nil {
		t.Fatal("spawned without an intent record")
	}
	if len(g.pool.Status()) != 0 || len(g.model.snapshot()) != 0 {
		t.Fatal("failed intent started a child")
	}
}

func TestDelegationToolRejectsBadArguments(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	tool := NewDelegate(f.pool)
	environment := &sandbox.FakeEnvironment{}
	for _, arguments := range []string{
		`{"action":"spawn"}`,
		`{"action":"missing"}`,
		`{"action":"wait","timeout_ms":30001}`,
		`{"action":"wait","unknown":true}`,
		`{"action":"spawn","task":"done","isolated":"true"}`,
	} {
		if _, err := tool.Execute(context.Background(), jsontext.Value(arguments), environment); err == nil {
			t.Errorf("accepted %s", arguments)
		}
	}
	var parameters map[string]any
	if err := json.Unmarshal(tool.Definition().Parameters, &parameters); err != nil {
		t.Fatal(err)
	}
	properties := parameters["properties"].(map[string]any)
	if properties["isolated"].(map[string]any)["default"] != false {
		t.Fatal("isolated default")
	}
	if tool.ReadOnly() {
		t.Fatal("delegate reported read-only")
	}
}

func TestDelegationListDetailAndStamp(t *testing.T) {
	root := t.TempDir()
	opsFixture := func(session, id string, started, finished uint64, status string) (string, string) {
		delegation := filepath.Join(root, "delegation")
		directory := filepath.Join(delegation, session)
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
		for _, dir := range []string{delegation, directory} {
			if err := os.Chmod(dir, 0o700); err != nil {
				t.Fatal(err)
			}
		}
		eventPath := filepath.Join(directory, id+".json")
		journalPath := replaceExtension(eventPath, "jsonl")
		event := map[string]any{
			"id": id, "task": "inspect the failure", "started": started, "status": status,
			"output": "working output", "output_truncated": false, "error": nil,
			"workspace": filepath.Join(root, "work"), "evidence": eventPath, "finished": finished,
		}
		data, err := json.Marshal(event)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(eventPath, data, 0o600); err != nil {
			t.Fatal(err)
		}
		records := []map[string]any{
			{"version": 1, "id": 1, "parent": nil, "entry": map[string]any{"type": "delegation", "id": id, "parent_session": session}},
			{"version": 1, "id": 2, "parent": 1, "entry": map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": "checking the logs", "tool_calls": []any{}, "is_error": false}}},
			{"version": 1, "id": 3, "parent": 2, "entry": map[string]any{"type": "tool_intent", "id": "call-1", "name": "search"}},
			{"version": 1, "id": 4, "parent": 3, "entry": map[string]any{"type": "tool_outcome", "id": "call-1", "message": map[string]any{"role": "tool", "text": "rg failure", "is_error": false}}},
		}
		var body strings.Builder
		for _, record := range records {
			encoded, err := json.Marshal(record)
			if err != nil {
				t.Fatal(err)
			}
			body.Write(encoded)
			body.WriteByte('\n')
		}
		if err := os.WriteFile(journalPath, []byte(body.String()), 0o600); err != nil {
			t.Fatal(err)
		}
		return eventPath, journalPath
	}
	eventPath, _ := opsFixture("s1", "agent-a", 100, 120, "completed")
	opsFixture("s2", "agent-b", 90, 95, "failed")
	all, err := ListDelegation(root, nil)
	if err != nil || len(all) != 2 || all[0].ID != "agent-a" || all[0].FinishedAt != 120 {
		t.Fatalf("all: %#v %v", all, err)
	}
	if strings.Contains(all[0].Task, root) {
		t.Fatal("listing leaked a host path")
	}
	session := "s2"
	only, err := ListDelegation(root, &session)
	if err != nil || len(only) != 1 || only[0].ID != "agent-b" {
		t.Fatalf("only: %#v %v", only, err)
	}
	summary, transcript, err := DelegationDetail(root, "s1", "agent-a")
	if err != nil || summary.SessionID != "s1" || len(transcript) != 3 {
		t.Fatalf("detail: %#v %#v %v", summary, transcript, err)
	}
	if transcript[0].Role != "assistant" || !strings.Contains(transcript[0].Text, "checking the logs") {
		t.Fatal(transcript[0])
	}
	if transcript[1].Role != "tool" || transcript[1].Tool == nil || *transcript[1].Tool != "search" {
		t.Fatal(transcript[1])
	}
	if transcript[2].Role != "tool" || !strings.Contains(transcript[2].Text, "rg failure") {
		t.Fatal(transcript[2])
	}
	// Public records and symlinks are skipped, not listed.
	if err := os.Chmod(eventPath, 0o644); err != nil {
		t.Fatal(err)
	}
	if listed, err := ListDelegation(root, nil); err != nil || len(listed) != 1 || listed[0].ID != "agent-b" {
		t.Fatalf("public record listed: %#v %v", listed, err)
	}
	if err := os.Chmod(eventPath, 0o600); err != nil {
		t.Fatal(err)
	}
	// The stamp changes with a record without opening it and ignores partial writes.
	s1 := "s1"
	first, err := DelegationListStamp(root, &s1)
	if err != nil {
		t.Fatal(err)
	}
	second, err := DelegationListStamp(root, &s1)
	if err != nil || !first.Equal(second) {
		t.Fatal(err)
	}
	time.Sleep(2 * time.Millisecond)
	record := map[string]any{
		"id": "agent-a", "task": "inspect the failure", "started": 100, "finished": 120,
		"status": "failed", "output": "working output", "output_truncated": false,
		"error": "failed", "workspace": filepath.Join(root, "work"), "evidence": eventPath,
	}
	data, err := json.Marshal(record)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(eventPath, data, 0o600); err != nil {
		t.Fatal(err)
	}
	changed, err := DelegationListStamp(root, &s1)
	if err != nil || first.Equal(changed) {
		t.Fatal("stamp did not change", err)
	}
	listed, err := ListDelegation(root, &s1)
	if err != nil || len(listed) != 1 || listed[0].Status != "failed" {
		t.Fatalf("listed: %#v %v", listed, err)
	}
	partial := filepath.Join(root, "delegation", "s1", "agent-partial.json")
	if err := os.WriteFile(partial, []byte(`{"id":`), 0o600); err != nil {
		t.Fatal(err)
	}
	partialStamp, err := DelegationListStamp(root, &s1)
	if err != nil || changed.Equal(partialStamp) {
		t.Fatal("partial file did not change the stamp", err)
	}
	if listed, err := ListDelegation(root, &s1); err != nil || len(listed) != 1 {
		t.Fatalf("partial file listed: %#v %v", listed, err)
	}
	if err := os.Remove(partial); err != nil {
		t.Fatal(err)
	}
	after, err := DelegationListStamp(root, &s1)
	if err != nil || partialStamp.Equal(after) {
		t.Fatal("removal did not change the stamp", err)
	}
}

func TestDelegationApplyHalfFailureStaysUnapplied(t *testing.T) {
	f := newDelegationFixture(t, 1, policy.ModeExec)
	child, err := f.pool.SpawnIsolated(context.Background(), "write first.txt")
	if err != nil {
		t.Fatal(err)
	}
	event := terminalEvents(t, f.pool, 1)[0]
	if event.Workspace == nil {
		t.Fatal(event)
	}
	if err := os.Remove(filepath.Join(*event.Workspace, "deep", "nested", "source.txt")); err != nil {
		t.Fatal(err)
	}
	if _, err := f.pool.Inspect(child); err != nil {
		t.Fatal(err)
	}
	locked := filepath.Join(f.workspace, "deep", "nested")
	if err := os.Chmod(locked, 0o555); err != nil {
		t.Fatal(err)
	}
	_, err = f.pool.Apply(child)
	if err := os.Chmod(locked, 0o755); err != nil {
		t.Fatal(err)
	}
	if err == nil || !strings.Contains(err.Error(), "permission denied") {
		t.Fatalf("apply error: %v", err)
	}
	if _, err := os.Stat(filepath.Join(f.workspace, "first.txt")); err != nil {
		t.Fatal("first file was not written before the deletion")
	}
	if _, err := os.Stat(filepath.Join(locked, "source.txt")); err != nil {
		t.Fatal("deletion succeeded on a locked directory")
	}
	if _, retry := f.pool.Apply(child); retry == nil || strings.Contains(retry.Error(), "already been applied") {
		t.Fatalf("retry: %v", retry)
	}
}
