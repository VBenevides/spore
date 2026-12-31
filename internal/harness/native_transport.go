package harness

import (
	"context"

	"github.com/VBenevides/spore/internal/models"
)

// NativeStream uses the host-selected route and token with slim transport
// formatting. It does not read credentials, refresh accounts, or select billing.
func NativeStream(ctx context.Context, config *Config, key models.Secret, request models.Request, contextWindow uint, events chan<- models.Event, disableReasoning bool) (models.Reply, error) {
	if err := request.CheckImages(); err != nil {
		return models.Reply{}, err
	}
	kind := models.Codex
	if config.Provider != nil {
		kind = *config.Provider
	}
	endpoint := ""
	if config.Endpoint != nil {
		endpoint = *config.Endpoint
	}
	provider, err := models.NewHTTPProvider(kind, config.ModelID(), key, endpoint, "")
	if err != nil {
		return models.Reply{}, err
	}
	if err := provider.SetLimits(contextWindow, request.MaxOutputTokens); err != nil {
		return models.Reply{}, err
	}
	provider.NoReasoningReplay = !config.ReasoningTrace
	provider.PiCompatibility = true
	if disableReasoning {
		return provider.WithoutReasoning().Stream(ctx, request, events)
	}
	if err := provider.SetReasoning(config.ReasoningEffort); err != nil {
		return models.Reply{}, err
	}
	return provider.Stream(ctx, request, events)
}
