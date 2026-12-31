// Resolve stored reasoning preferences against the selected model's plan.
package harness

import (
	"slices"

	"github.com/VBenevides/spore/internal/models"
)

func reviewedReasoningEfforts(kind models.Kind, modelID string) ([]string, bool) {
	if kind != models.OpenCodeGo {
		return nil, false
	}
	switch modelID {
	case "deepseek-v4.1-flash":
		return []string{"low", "medium", "high", "max"}, true
	case "deepseek-v4-pro":
		return []string{"high", "max"}, true
	}
	return nil, false
}

func reasoningPlan(kind models.Kind, stateDir, modelID string) *models.ReasoningPlan {
	return ReasoningPlanFromCache(kind, stateDir, modelID)
}

// ReasoningLevelsForEndpoint lists the advertised levels.
func ReasoningLevelsForEndpoint(kind models.Kind, stateDir, modelID string, endpoint *string) []models.ReasoningEffort {
	if _, compatible := kind.Endpoint(); compatible {
		if plan := CompatibleReasoningPlan(kind, stateDir, endpoint, modelID); plan != nil {
			return plan.Supported
		}
		return nil
	}
	provider, err := models.NewHTTPProvider(kind, modelID, models.NewSecret(""), "", "capability-check")
	if err != nil {
		return nil
	}
	if kind == models.OpenCode || kind == models.OpenCodeGo {
		if plan := reasoningPlan(kind, stateDir, modelID); plan != nil {
			provider.SetReasoningPlan(plan)
		}
	}
	return provider.ReasoningLevels()
}

// CachedReasoningLevelsForEndpoint lists advertised levels without network I/O.
func CachedReasoningLevelsForEndpoint(kind models.Kind, stateDir, modelID string, endpoint *string) []models.ReasoningEffort {
	if _, compatible := kind.Endpoint(); compatible {
		if plan := CachedCompatibleReasoningPlan(kind, stateDir, endpoint, modelID); plan != nil {
			return plan.Supported
		}
		return nil
	}
	return ReasoningLevelsForEndpoint(kind, stateDir, modelID, endpoint)
}

// ResolveReasoningEffort keeps a supported preference or selects the highest level.
func ResolveReasoningEffort(kind models.Kind, stateDir, modelID string, effort *models.ReasoningEffort) *models.ReasoningEffort {
	return ResolveReasoningEffortForEndpoint(kind, stateDir, modelID, effort, nil)
}

// ResolveReasoningEffortForEndpoint keeps a supported preference, otherwise
// selects the highest advertised level and clears a plan-less preference.
func ResolveReasoningEffortForEndpoint(kind models.Kind, stateDir, modelID string, effort *models.ReasoningEffort, endpoint *string) *models.ReasoningEffort {
	if effort == nil {
		return nil
	}
	levels := ReasoningLevelsForEndpoint(kind, stateDir, modelID, endpoint)
	if slices.Contains(levels, *effort) {
		value := *effort
		return &value
	}
	if len(levels) == 0 {
		return nil
	}
	highest := slices.Max(levels)
	return &highest
}

func endpointForKind(config *Config, kind models.Kind) *string {
	value := config.EndpointFor(kind)
	if value == nil {
		return nil
	}
	return value
}
