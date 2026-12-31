package harness

import (
	"encoding/json/jsontext"
	"errors"
	"os"
	"path/filepath"

	"github.com/VBenevides/spore/internal/protocol"
)

// persistSettingLocked stores one setting at the current revision.
func (a *Application) persistSettingLocked(key string, value jsontext.Value) error {
	store := NewSettingsStore(filepath.Join(a.config.StateDir, "settings.json"))
	current, err := store.Snapshot(&a.config)
	if err != nil {
		return err
	}
	_, err = store.Apply(protocol.SettingsUpdate{Revision: current.Revision, Changes: map[string]jsontext.Value{key: value}})
	return err
}

// SaveControl saves one control and leaves the live session unchanged, so a
// running turn keeps its own settings. A read-only host saves no mode and no
// delegation.
func (a *Application) SaveControl(key string, value any) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.readOnlyHost && key != "adhd" {
		return nil
	}
	return a.persistSettingLocked(key, mustJSON(value))
}

// SaveFallback saves the fallback route and leaves the live session unchanged.
func (a *Application) SaveFallback(value *string) error {
	route, err := parseFallback(value)
	if err != nil {
		return err
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	config := a.config
	config.DefaultModels = copyDefaultModels(config.DefaultModels)
	config.LaunchDefaultModels = copyDefaultModels(config.LaunchDefaultModels)
	applyFallbackRoute(&config, route)
	return a.persistFallbackLocked(&config, route)
}

// BackendStatus is the backend of the live environment, the one the next open
// of this session uses, and the configured one.
func (a *Application) BackendStatus() (running, next, configured string) {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.backendName, a.EffectiveBackend(), a.config.Backend
}

// SetSandbox stores the backend of this session; an empty name clears it. It
// returns a function that restores the previous choice.
func (a *Application) SetSandbox(backend string) (func() error, error) {
	a.mu.RLock()
	defer a.mu.RUnlock()
	state, session := a.config.StateDir, a.sessionID
	previous := SessionBackend(state, session)
	if err := WriteScope(state, session, backend); err != nil {
		return nil, err
	}
	return func() error { return WriteScope(state, session, previous) }, nil
}

// SetDelegation enables or disables sub-agents and saves the choice.
func (a *Application) SetDelegation(enabled bool) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.reservedTurn != "" {
		return errors.New("wait for the active turn before changing delegation")
	}
	if enabled && a.readOnlyHost {
		return errors.New("read-only host inspection does not permit delegation")
	}
	if enabled != a.config.DelegationEnabled {
		if enabled {
			if a.config.MaxSubagents < 1 || a.config.MaxSubagents > 8 {
				return errors.New("max_subagents must be 1 through 8 for delegation")
			}
			config := a.config
			config.DelegationEnabled = true
			pool, err := NewDelegationPool(config, a.backend, a.provider, a.sessionID)
			if err != nil {
				return err
			}
			a.delegation = pool
			a.agent.SetTool("delegate", NewDelegate(pool))
		} else {
			a.agent.SetTool("delegate", nil)
			if a.delegation != nil {
				_ = a.delegation.Shutdown()
				a.delegation = nil
			}
		}
		a.config.DelegationEnabled = enabled
		guard := a.guard
		if a.config.Yolo {
			guard = nil
		}
		a.agent.SetPolicy(a.toolPolicyFor(&a.config, guard))
	}
	if a.readOnlyHost {
		return nil
	}
	return a.persistSettingLocked("delegation_enabled", mustJSON(enabled))
}

func applyFallbackRoute(config *Config, route *RoleRoute) {
	if defaults := config.DefaultModels; defaults != nil {
		var secondary *DefaultModel
		if route != nil {
			secondary = &DefaultModel{Provider: route.Provider, Model: route.Model}
			if prior := defaults.Secondary; prior != nil && prior.Provider == route.Provider && prior.Model == route.Model {
				secondary.Thinking = prior.Thinking
			}
		}
		defaults.Secondary = secondary
		return
	}
	if defaults := config.LaunchDefaultModels; defaults != nil {
		defaults.Secondary = nil
		if route != nil {
			defaults.Secondary = &DefaultModel{Provider: route.Provider, Model: route.Model, Thinking: config.ReasoningEffort}
		}
	}
	config.Fallback = route
}

// SetFallback sets or clears the quota fallback route and saves it.
func (a *Application) SetFallback(value *string) error {
	route, err := parseFallback(value)
	if err != nil {
		return err
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.reservedTurn != "" {
		return errors.New("wait for the active turn before changing models")
	}
	config := a.config
	config.DefaultModels = copyDefaultModels(config.DefaultModels)
	config.LaunchDefaultModels = copyDefaultModels(config.LaunchDefaultModels)
	applyFallbackRoute(&config, route)
	config.ResolveReasoning()
	if config.Script != nil {
		a.config = config
	} else if err := a.useRouteLocked(config, nil); err != nil {
		return err
	}
	return a.persistFallbackLocked(&a.config, route)
}

func parseFallback(value *string) (*RoleRoute, error) {
	if value == nil {
		return nil, nil
	}
	route, err := ParseRoleRoute(*value)
	if err != nil {
		return nil, err
	}
	return &route, route.ValidateRoleRoute()
}

func (a *Application) persistFallbackLocked(config *Config, route *RoleRoute) error {
	if config.DefaultModels != nil {
		return a.persistSettingLocked("default_models.secondary", mustJSON(config.DefaultModels.Secondary))
	}
	var label *string
	if route != nil {
		text := route.Label()
		label = &text
	}
	return a.persistSettingLocked("fallback", mustJSON(label))
}

// MemoryStats is the /stats report of the live session.
func (a *Application) MemoryStats() (map[string]any, error) {
	a.mu.RLock()
	defer a.mu.RUnlock()
	if a.reservedTurn != "" {
		return nil, errors.New("wait for the active turn before using this command")
	}
	records := a.session.Records()
	report := MemoryReport(a.sessionID, SessionPath(a.config.StateDir, a.sessionID), records, len(PageBounds(records)))
	report["records_rss_bytes"] = a.recordsRSS
	if peak, ok := PeakRSSBytes(uint32(os.Getpid())); ok {
		report["peak_rss_bytes"] = peak
	}
	return report, nil
}
