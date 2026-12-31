// Route changes between turns: promotion after a fallback served a request,
// the switch after quota ended, and the return to a recovered route.

package harness

import (
	"errors"
	"fmt"

	"github.com/VBenevides/spore/internal/models"
)

// followRouteLocked serves the next turns from route without pinning it.
func (a *Application) followRouteLocked(route DefaultModel) error {
	if a.delegation != nil {
		if err := a.delegation.EnsureIdle(); err != nil {
			return err
		}
	}
	if a.config.Script != nil {
		return errors.New("scripted sessions cannot select live providers")
	}
	if err := validateModelID(route.Model); err != nil {
		return err
	}
	config := a.config
	kind, model := route.Provider, route.Model
	if config.Provider == nil || *config.Provider != kind {
		config.Endpoint = compatibleEndpoint(&config, kind)
	}
	config.Provider, config.Model, config.ReasoningEffort = &kind, &model, route.Thinking
	config.ResolveReasoning()
	return a.useRouteLocked(config, map[string]any{
		"type": "model", "provider": kind, "model": model,
		"thinking": config.ReasoningEffort, "pinned": config.PinnedModel != nil,
	})
}

func (a *Application) servesLocked(route DefaultModel) bool {
	return a.config.Provider != nil && *a.config.Provider == route.Provider && a.config.ModelID() == route.Model
}

// nextRouteLocked is the next default route that can serve. An explicit
// selection never advances by itself.
func (a *Application) nextRouteLocked() (DefaultModel, bool) {
	if a.config.Script != nil || a.config.PinnedModel != nil {
		return DefaultModel{}, false
	}
	defaults := a.config.EffectiveDefaultModels()
	listed := false
	for _, entry := range defaults.Routes() {
		if a.servesLocked(*entry.Route) {
			listed = true
		} else if listed && routeAvailable(entry.Route.Provider, a.config.StateDir) {
			return *entry.Route, true
		}
	}
	return DefaultModel{}, false
}

func modelLabel(kind models.Kind, model string) string { return ProviderName(kind) + "/" + model }

// PrepareRoute picks the route that serves the next turn and returns the
// notices of a change. A second call changes nothing.
func (a *Application) PrepareRoute() []string {
	a.mu.Lock()
	defer a.mu.Unlock()
	var notices []string
	if a.config.Provider != nil && a.config.PinnedModel == nil {
		defaults := a.config.EffectiveDefaultModels()
		for _, entry := range defaults.Routes() {
			// A route that no slot names ranks below all of them.
			if a.servesLocked(*entry.Route) {
				break
			}
			if !routeAvailable(entry.Route.Provider, a.config.StateDir) {
				continue
			}
			previous := a.routeRole()
			if a.followRouteLocked(*entry.Route) == nil {
				notices = append(notices, fmt.Sprintf("%s route has quota again; switched from %s to %s (%s).",
					entry.Slot, previous, entry.Slot, modelLabel(entry.Route.Provider, entry.Route.Model)))
			}
			break
		}
	}
	if a.config.Provider != nil && !routeAvailable(*a.config.Provider, a.config.StateDir) {
		if next, ok := a.nextRouteLocked(); ok && a.followRouteLocked(next) == nil {
			notices = append(notices, fmt.Sprintf("Primary route is unavailable; switched to %s.", modelLabel(next.Provider, next.Model)))
		}
	}
	return notices
}

func (a *Application) resetFallbackLocked() {
	if a.fallbackUsed != nil {
		a.fallbackUsed.Store(0)
	}
}

// promoteFallback keeps the fallback route that served a completed request. The
// flag is consumed also when the switch fails.
func (a *Application) promoteFallback() string {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.fallbackUsed == nil {
		return ""
	}
	index := a.fallbackUsed.Swap(0)
	if index == 0 || index >= uint64(len(a.fallbackRoutes)) {
		return ""
	}
	route := a.fallbackRoutes[index]
	if err := a.followRouteLocked(route); err != nil {
		return "Could not activate quota fallback: " + err.Error()
	}
	return fmt.Sprintf("Quota exhausted; switched to %s.", modelLabel(route.Provider, route.Model))
}

// quotaEnded reports a quota-shaped failure that ended a turn.
func quotaEnded(err error) bool {
	var failure *models.Error
	if !errors.As(err, &failure) {
		return false
	}
	for failure.Kind == models.RetryExhausted && failure.Source != nil {
		failure = failure.Source
	}
	return failure.Kind == models.Quota ||
		failure.Kind == models.ProviderRejected && (failure.Status == 402 || failure.Status == 429)
}

// quotaEnding moves the next turn after quota ended this one.
func (a *Application) quotaEnding(err error) string {
	a.mu.Lock()
	defer a.mu.Unlock()
	if !quotaEnded(err) {
		if err != nil {
			a.resetFallbackLocked()
		}
		return ""
	}
	provider := models.Codex
	if a.config.Provider != nil {
		provider = *a.config.Provider
	}
	ended := modelLabel(provider, a.config.ModelID())
	if a.config.PinnedModel == nil {
		if next, ok := a.nextRouteLocked(); ok && a.followRouteLocked(next) == nil {
			return fmt.Sprintf("Quota ended for %s. Switched to %s for the next turn and the rest of this session.",
				ended, modelLabel(next.Provider, next.Model))
		}
	}
	a.resetFallbackLocked()
	if a.config.PinnedModel != nil {
		return fmt.Sprintf("Quota ended for %s. The selected provider/model remains pinned. Select another provider/model explicitly to switch.", ended)
	}
	return fmt.Sprintf("Quota ended for %s. No other listed model has quota.", ended)
}
