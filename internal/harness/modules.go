package harness

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Modules owns explicitly selected, compiled-in feature modules. Registering a
// module grants no tool authority. Hooks must honor their deadline contexts.
type Modules struct {
	mu          sync.Mutex
	available   map[string]agent.FeatureModule
	active      []agent.FeatureModule
	hookTimeout time.Duration
}

func NewModules() *Modules {
	return &Modules{available: map[string]agent.FeatureModule{}, hookTimeout: 3 * time.Second}
}
func validModuleName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for _, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < '0' || b > '9') && b != '_' {
			return false
		}
	}
	return true
}
func (m *Modules) Names() []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	names := []string{}
	for name := range m.available {
		names = append(names, name)
	}
	sort.Strings(names)
	return names
}
func (m *Modules) Register(module agent.FeatureModule) error {
	if module == nil {
		return questionDenied("unsupported module identity, contract version, or capability")
	}
	name := module.Name()
	invalid := !validModuleName(name) || module.ContractVersion() != 1
	for _, capability := range module.Capabilities() {
		invalid = invalid || capability != "tools"
	}
	if invalid {
		return questionDenied("unsupported module identity, contract version, or capability")
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.available == nil {
		m.available = map[string]agent.FeatureModule{}
	}
	if _, ok := m.available[name]; ok {
		return questionDenied("duplicate module " + name)
	}
	m.available[name] = module
	return nil
}
func (m *Modules) runHook(parent context.Context, hook func(context.Context) error, stage string) error {
	if parent.Err() != nil {
		return sandbox.ErrCancelled
	}
	timeout := m.hookTimeout
	if timeout <= 0 {
		timeout = 3 * time.Second
	}
	ctx, cancel := context.WithTimeout(parent, timeout)
	defer cancel()
	result := make(chan error, 1)
	go func() {
		defer func() {
			if recover() != nil {
				result <- &sandbox.Error{Kind: sandbox.KindFailed, Message: "module hook panicked"}
			}
		}()
		result <- hook(ctx)
	}()
	select {
	case err := <-result:
		return err
	case <-ctx.Done():
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			return &sandbox.Error{Kind: sandbox.KindFailed, Message: "module " + stage + " deadline exceeded"}
		}
		return sandbox.ErrCancelled
	}
}
func (m *Modules) cleanup(module agent.FeatureModule) error {
	return m.runHook(context.Background(), module.Shutdown, "shutdown")
}
func (m *Modules) Activate(ctx context.Context, names []string, base []agent.Tool) ([]agent.Tool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(m.active) > 0 {
		return nil, questionDenied("modules cannot change during an active environment")
	}
	selected := map[string]bool{}
	for _, name := range names {
		if m.available[name] == nil || selected[name] {
			return nil, questionDenied("unknown or duplicate module selection")
		}
		selected[name] = true
	}
	tools := slices.Clone(base)
	toolNames := map[string]bool{}
	for _, tool := range base {
		toolNames[tool.Definition().Name] = true
	}
	for _, name := range names {
		module := m.available[name]
		var added []agent.Tool
		err := m.runHook(ctx, func(ctx context.Context) error {
			if err := module.Activate(ctx); err != nil {
				return err
			}
			added = module.Tools()
			return nil
		}, "activation")
		if err == nil {
			for _, tool := range added {
				if tool == nil || toolNames[tool.Definition().Name] {
					err = questionDenied("module tool name conflicts with an enabled tool")
					break
				}
				toolNames[tool.Definition().Name] = true
				tools = append(tools, tool)
			}
		}
		if err != nil {
			currentCleanup := m.cleanup(module)
			priorCleanup := m.shutdownLocked()
			return nil, &sandbox.Error{Kind: sandbox.KindFailed, Message: fmt.Sprintf("module %s failed: %v; failed-module cleanup: %v; previous-module cleanup: %v", name, err, currentCleanup, priorCleanup)}
		}
		m.active = append(m.active, module)
	}
	return tools, nil
}
func (m *Modules) shutdownLocked() error {
	failures := []string{}
	for len(m.active) > 0 {
		last := len(m.active) - 1
		module := m.active[last]
		m.active = m.active[:last]
		if err := m.cleanup(module); err != nil {
			failures = append(failures, module.Name()+": "+err.Error())
		}
	}
	if len(failures) > 0 {
		return &sandbox.Error{Kind: sandbox.KindFailed, Message: strings.Join(failures, "; ")}
	}
	return nil
}
func (m *Modules) Shutdown() error { m.mu.Lock(); defer m.mu.Unlock(); return m.shutdownLocked() }
