package harness

// Route changes of a live application. Each one needs an idle turn.

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"maps"
	"path/filepath"

	"github.com/VBenevides/spore/internal/models"
)

// CurrentModelID is the model that a listing marks as current.
func (a *Application) CurrentModelID() string {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.provider.Model().ID
}

func (a *Application) idleForRouteLocked() error {
	if a.reservedTurn != "" {
		return errors.New("wait for the active turn before changing models")
	}
	if a.delegation != nil {
		return a.delegation.EnsureIdle()
	}
	return nil
}

// useRouteLocked builds and validates the route before it records and installs it.
func (a *Application) useRouteLocked(config Config, record map[string]any) error {
	provider, used, routes, err := providerBundle(&config, a.secrets)
	if err != nil {
		return err
	}
	if record != nil {
		if err := a.session.Append(mustJSON(record)); err != nil {
			return err
		}
	}
	a.config, a.provider, a.fallbackUsed, a.fallbackRoutes = config, provider, used, routes
	a.context = ConfiguredContextManager(&config, provider)
	if a.delegation != nil {
		a.delegation.SetProvider(provider)
	}
	live := config
	a.agent.SetProvider(provider, NativeContext(&live, provider, a.context))
	return nil
}

// SelectModel switches and pins the session route.
func (a *Application) SelectModel(name, model string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if err := a.idleForRouteLocked(); err != nil {
		return err
	}
	if a.config.Script != nil {
		if name == "scripted" && model == a.provider.Model().ID {
			return nil
		}
		return errors.New("scripted sessions cannot select live providers")
	}
	if err := validateModelID(model); err != nil {
		return err
	}
	kind, err := routeKind(name)
	if err != nil {
		return err
	}
	config := a.config
	if config.Provider == nil || *config.Provider != kind {
		config.Endpoint = compatibleEndpoint(&config, kind)
	}
	config.Provider, config.Model = &kind, &model
	config.PinnedModel = &RoleRoute{Provider: kind, Model: model}
	config.ResolveReasoning()
	return a.useRouteLocked(config, map[string]any{
		"type": "model", "provider": kind, "model": model,
		"thinking": config.ReasoningEffort, "pinned": true,
	})
}

// UseEndpoint switches to a model of a compatible endpoint that login saved.
func (a *Application) UseEndpoint(kind models.Kind, endpoint, model string) error {
	a.mu.Lock()
	name, compatible := kind.Endpoint()
	if compatible {
		endpoints := maps.Clone(a.config.Endpoints)
		if endpoints == nil {
			endpoints = map[string]string{}
		}
		endpoints[name] = endpoint
		a.config.Endpoints = endpoints
	}
	a.mu.Unlock()
	if !compatible {
		return errors.New("not an OpenAI-compatible endpoint")
	}
	return a.SelectModel(string(kind), model)
}

// copyDefaultModels keeps an edit of one route out of the live configuration.
func copyDefaultModels(source *DefaultModels) *DefaultModels {
	if source == nil {
		return nil
	}
	copied := *source
	for _, slot := range copied.slots() {
		if *slot != nil {
			route := **slot
			*slot = &route
		}
	}
	return &copied
}

// activeRouteLocked names the selected model, or the default primary model. The
// kind is nil when there is no route.
func (a *Application) activeRouteLocked() (*models.Kind, string) {
	if a.config.Provider != nil {
		return a.config.Provider, a.config.ModelID()
	}
	defaults := a.config.DefaultModels
	if defaults == nil {
		defaults = a.config.LaunchDefaultModels
	}
	if defaults == nil || defaults.Primary == nil {
		return nil, ""
	}
	return &defaults.Primary.Provider, defaults.Primary.Model
}

func (a *Application) reasoningLevelsLocked() []models.ReasoningEffort {
	kind, model := a.activeRouteLocked()
	if kind == nil {
		return nil
	}
	return ReasoningLevelsForEndpoint(*kind, a.config.StateDir, model, compatibleEndpoint(&a.config, *kind))
}

// SetThinking sets or clears the reasoning level and saves it as the default.
func (a *Application) SetThinking(value *string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if err := a.idleForRouteLocked(); err != nil {
		return err
	}
	if a.config.Script != nil {
		return errors.New("scripted sessions cannot change thinking levels")
	}
	var effort *models.ReasoningEffort
	if value != nil {
		var parsed models.ReasoningEffort
		if err := json.Unmarshal(mustJSON(*value), &parsed); err != nil {
			return fmt.Errorf("invalid thinking level: %w", err)
		}
		supported := false
		for _, level := range a.reasoningLevelsLocked() {
			supported = supported || level == parsed
		}
		if !supported {
			return errors.New("thinking level is unsupported for this model")
		}
		effort = &parsed
	}
	config := a.config
	config.ReasoningEffort = effort
	config.DefaultModels = copyDefaultModels(config.DefaultModels)
	config.LaunchDefaultModels = copyDefaultModels(config.LaunchDefaultModels)
	if config.Provider != nil && config.DefaultModels != nil {
		if route := config.DefaultModels.RouteMut(*config.Provider, config.ModelID()); route != nil {
			route.Thinking = effort
		}
	}
	if config.DefaultModels == nil && config.LaunchDefaultModels != nil {
		for _, route := range []*DefaultModel{config.LaunchDefaultModels.Primary, config.LaunchDefaultModels.Secondary} {
			if route != nil {
				route.Thinking = effort
			}
		}
	}
	config.ResolveReasoning()
	if err := a.useRouteLocked(config, map[string]any{"type": "thinking", "effort": effort}); err != nil {
		return err
	}
	key, setting := "reasoning_effort", mustJSON(effort)
	if a.config.DefaultModels != nil && a.config.Provider != nil {
		for _, route := range a.config.DefaultModels.Routes() {
			if route.Route.Provider == *a.config.Provider && route.Route.Model == a.config.ModelID() {
				key, setting = "default_models."+route.Slot, mustJSON(route.Route)
				break
			}
		}
	}
	return a.persistSettingLocked(key, setting)
}

// AddModel saves one explicit provider and model pair for the workspace.
func (a *Application) AddModel(name, model string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.config.Script != nil {
		return errors.New("scripted sessions cannot add live models")
	}
	kind, err := a.checkedModelLocked(name, model)
	if err != nil {
		return err
	}
	// A corrupt legacy catalog must not turn a successful write into a late error.
	if _, err := readLegacyModels(a.config.StateDir); err != nil {
		return err
	}
	return addUserModel(a.config.Workspace, kind, model)
}

// RemoveModel removes one explicitly added pair.
func (a *Application) RemoveModel(name, model string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.config.Script != nil {
		return errors.New("scripted sessions cannot remove live models")
	}
	kind, err := a.checkedModelLocked(name, model)
	if err != nil {
		return err
	}
	return removeUserModel(a.config.Workspace, kind, model)
}

func (a *Application) checkedModelLocked(name, model string) (models.Kind, error) {
	if err := validateModelID(model); err != nil {
		return "", err
	}
	return routeKind(name)
}

// LogoutAccount removes one account. Removing the last account of a compatible
// endpoint removes the endpoint, unless a setting still uses it.
func (a *Application) LogoutAccount(provider, id string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	kind, known := ParseProviderName(provider)
	compatible := false
	if known {
		_, compatible = kind.Endpoint()
	}
	last := false
	if compatible {
		snapshot, err := CredentialStore(a.config.StateDir).Snapshot()
		if err != nil {
			return err
		}
		last = true
		for _, account := range snapshot.Infos(accountPool(provider)) {
			last = last && account.ID == id
		}
	}
	store := NewSettingsStore(filepath.Join(a.config.StateDir, "settings.json"))
	if last {
		used, err := store.EndpointInUse(kind)
		if err != nil {
			return err
		}
		if used || a.config.Provider != nil && *a.config.Provider == kind {
			return fmt.Errorf("%s is in use; choose another model for every setting that uses it first", ProviderName(kind))
		}
	}
	if err := RemoveAccount(a.config.StateDir, provider, id); err != nil {
		return err
	}
	if last {
		return store.RemoveEndpoint(kind)
	}
	return nil
}
