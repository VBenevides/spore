package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type moduleFixture struct {
	name         string
	version      uint32
	capabilities []string
	calls        atomic.Int32
	tools        []agent.Tool
	activate     func(context.Context) error
	shutdown     func(context.Context) error
}

func (f *moduleFixture) Name() string            { return f.name }
func (f *moduleFixture) ContractVersion() uint32 { return f.version }
func (f *moduleFixture) Capabilities() []string  { return f.capabilities }
func (f *moduleFixture) Tools() []agent.Tool     { f.calls.Add(1); return f.tools }
func (f *moduleFixture) Activate(ctx context.Context) error {
	f.calls.Add(1)
	if f.activate != nil {
		return f.activate(ctx)
	}
	return nil
}
func (f *moduleFixture) Shutdown(ctx context.Context) error {
	f.calls.Add(1)
	if f.shutdown != nil {
		return f.shutdown(ctx)
	}
	return nil
}

type moduleTool struct{}

func (moduleTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "module_tool"}
}
func (moduleTool) ReadOnly() bool { return true }
func (moduleTool) Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error) {
	return "", nil
}

func TestModuleToolsAreGatedByHostPolicy(t *testing.T) {
	modules := NewModules()
	must(t, modules.Register(&moduleFixture{name: "fixture", version: 1, tools: []agent.Tool{moduleTool{}}}))
	defer testutil.Call(t, modules.Shutdown)
	baseline := runtime.NumGoroutine()
	if tools, err := modules.Activate(context.Background(), nil, nil); err != nil || len(tools) != 0 {
		t.Fatal(err)
	}
	if runtime.NumGoroutine() > baseline {
		t.Fatal("disabled modules started a goroutine")
	}
	if !reflect.DeepEqual(modules.Names(), []string{"fixture"}) {
		t.Fatal(modules.Names())
	}
	tools, err := modules.Activate(context.Background(), []string{"fixture"}, nil)
	if err != nil || len(tools) != 1 {
		t.Fatal(err)
	}
	tool := tools[0]
	if err := policy.NewToolPolicy(policy.ModePlan).Authorize(context.Background(), tool.Definition().Name, tool.ReadOnly()); err == nil {
		t.Fatal("module bypassed host tool policy")
	}
	if err := policy.NewToolPolicy(policy.ModePlan, "module_tool").Authorize(context.Background(), tool.Definition().Name, tool.ReadOnly()); err != nil {
		t.Fatal(err)
	}
}

func TestRemovedToolsInSavedSettingsAreIgnored(t *testing.T) {
	path := filepath.Join(t.TempDir(), "config.json")
	must(t, os.WriteFile(path, []byte(`{"tools":["read","browser","runtime_contract"],"deferred_tools":["browser"],"modules":["runtime_contract"]}`), 0o600))
	config, err := LoadConfig(path)
	must(t, err)
	if !slices.Equal(config.Tools, []string{"read"}) || len(config.DeferredTools) != 0 || len(config.Modules) != 0 {
		t.Fatal(config.Tools, config.DeferredTools, config.Modules)
	}
}
func TestModulesValidateBeforeActivationAndPublishOnlyWhenSelected(t *testing.T) {
	modules := NewModules()
	for _, fixture := range []*moduleFixture{{name: "bad-name", version: 1}, {name: "bad", version: 2}, {name: "bad", version: 1, capabilities: []string{"credentials"}}} {
		if err := modules.Register(fixture); !errors.Is(err, sandbox.ErrDenied) || fixture.calls.Load() != 0 {
			t.Fatal("unsupported module activated")
		}
	}
	fixture := &moduleFixture{name: "fixture", version: 1, capabilities: []string{"tools"}}
	if err := modules.Register(fixture); err != nil {
		t.Fatal(err)
	}
	if err := modules.Register(fixture); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("duplicate module accepted")
	}
	if _, err := modules.Activate(context.Background(), []string{"missing"}, nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("unknown selection accepted")
	}
	if _, err := modules.Activate(context.Background(), []string{"fixture", "fixture"}, nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("duplicate selection accepted")
	}
	if _, err := modules.Activate(context.Background(), nil, nil); err != nil || fixture.calls.Load() != 0 {
		t.Fatal("disabled module initialized")
	}
	if _, err := modules.Activate(context.Background(), []string{"fixture"}, nil); err != nil || fixture.calls.Load() != 2 {
		t.Fatal(err)
	}
	if _, err := modules.Activate(context.Background(), nil, nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("active modules changed")
	}
	if err := modules.Shutdown(); err != nil || fixture.calls.Load() != 3 {
		t.Fatal(err)
	}
}
func TestModuleFailureCleansCurrentAndPriorInReverseOrder(t *testing.T) {
	modules := NewModules()
	var mu sync.Mutex
	order := []string{}
	for _, name := range []string{"a", "b", "c"} {
		fixture := &moduleFixture{name: name, version: 1}
		fixture.shutdown = func(context.Context) error { mu.Lock(); order = append(order, name); mu.Unlock(); return nil }
		if name == "c" {
			fixture.activate = func(context.Context) error {
				return &sandbox.Error{Kind: sandbox.KindFailed, Message: "fixture failure"}
			}
		}
		if err := modules.Register(fixture); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := modules.Activate(context.Background(), []string{"a", "b", "c"}, nil); !errors.Is(err, sandbox.ErrFailed) {
		t.Fatal("failed activation accepted")
	}
	mu.Lock()
	defer mu.Unlock()
	if !reflect.DeepEqual(order, []string{"c", "b", "a"}) {
		t.Fatal(order)
	}
}
func TestModuleToolCollisionAndPanicContainment(t *testing.T) {
	for _, panicHook := range []bool{false, true} {
		modules := NewModules()
		fixture := &moduleFixture{name: "fixture", version: 1, tools: []agent.Tool{moduleTool{}}}
		if panicHook {
			fixture.activate = func(context.Context) error { panic("private panic value") }
		}
		if err := modules.Register(fixture); err != nil {
			t.Fatal(err)
		}
		_, err := modules.Activate(context.Background(), []string{"fixture"}, []agent.Tool{moduleTool{}})
		if !errors.Is(err, sandbox.ErrFailed) || strings.Contains(err.Error(), "private panic value") {
			t.Fatal("unsafe module failure", err)
		}
		if fixture.calls.Load() < 2 {
			t.Fatal("failed module not cleaned up")
		}
	}
}
func TestModuleActivationDeadlineCancelsHookAndStillCleansUp(t *testing.T) {
	modules := NewModules()
	modules.hookTimeout = time.Millisecond
	stopped := make(chan struct{})
	fixture := &moduleFixture{name: "fixture", version: 1, activate: func(ctx context.Context) error { defer close(stopped); <-ctx.Done(); return ctx.Err() }}
	if err := modules.Register(fixture); err != nil {
		t.Fatal(err)
	}
	if _, err := modules.Activate(context.Background(), []string{"fixture"}, nil); !errors.Is(err, sandbox.ErrFailed) {
		t.Fatal("missing activation deadline")
	}
	select {
	case <-stopped:
	case <-time.After(time.Second):
		t.Fatal("module hook ignored cancellation")
	}
	if fixture.calls.Load() != 2 {
		t.Fatal("timed out module not cleaned up")
	}
}
