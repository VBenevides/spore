package harness

import (
	"encoding/json/v2"
	"errors"

	"github.com/VBenevides/spore/internal/harness/secrets"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// ProxyRoute builds the one stateless route of the API proxy, without an agent,
// history, or fallback chain. It returns the provider and its route label.
func ProxyRoute(config Config) (models.Provider, string, error) {
	route := config.APIProxy.ProviderModel
	if config.PinnedModel != nil {
		route = config.PinnedModel.Label()
	}
	if route != "current" {
		selected, err := ParseRoleRoute(route)
		if err != nil {
			return nil, "", err
		}
		if config.Provider == nil || *config.Provider != selected.Provider {
			config.Endpoint = nil
		}
		config.Provider, config.Model, config.ReasoningEffort = &selected.Provider, &selected.Model, nil
	}
	if config.Provider == nil || config.ModelID() == "" {
		return nil, "", errors.New("select a model before enabling API requests")
	}
	if level := config.APIProxy.ReasoningLevel; level != "default" {
		var effort models.ReasoningEffort
		data, err := protocol.Encode(level)
		if err == nil {
			err = json.Unmarshal(data, &effort)
		}
		if err != nil {
			return nil, "", errors.New("invalid proxy reasoning level")
		}
		config.ReasoningEffort = &effort
	}
	config.DefaultModels = nil
	provider, err := RouteProvider(&config, *config.Provider, config.ModelID(), config.Endpoint)
	if err != nil {
		return nil, "", err
	}
	label := modelLabel(*config.Provider, provider.Model().ID)
	return secrets.Wrap(provider, secretFilter(&config)), label, nil
}
