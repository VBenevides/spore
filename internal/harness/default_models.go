// Ordered default model routes.
package harness

import (
	"encoding/json/v2"
	"errors"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// DefaultModel is one ordered default route.
type DefaultModel struct {
	protocol.Closed
	Provider models.Kind             `json:"provider"`
	Model    string                  `json:"model"`
	Thinking *models.ReasoningEffort `json:"thinking" wire:"default"`
}

type defaultModelWire struct {
	Provider string                  `json:"provider"`
	Model    string                  `json:"model"`
	Thinking *models.ReasoningEffort `json:"thinking"`
}

// MarshalJSON writes the provider catalog name, not the stored open_ai alias.
func (m DefaultModel) MarshalJSON() ([]byte, error) {
	return json.Marshal(defaultModelWire{Provider: ProviderName(m.Provider), Model: m.Model, Thinking: m.Thinking}, json.Deterministic(true))
}

// UnmarshalJSON reads one route with the closed member set.
func (m *DefaultModel) UnmarshalJSON(data []byte) error {
	var raw struct {
		protocol.Closed
		Provider string                  `json:"provider"`
		Model    string                  `json:"model"`
		Thinking *models.ReasoningEffort `json:"thinking" wire:"default"`
	}
	if err := protocol.Decode(data, &raw); err != nil {
		return err
	}
	provider, ok := ParseProviderName(raw.Provider)
	if !ok {
		return errors.New("unknown provider")
	}
	*m = DefaultModel{Provider: provider, Model: raw.Model, Thinking: raw.Thinking}
	return nil
}

// Validate checks the route and its reasoning level.
func (m DefaultModel) Validate(config *Config) error {
	route := RoleRoute{Provider: m.Provider, Model: m.Model}
	if err := route.ValidateRoleRoute(); err != nil {
		return err
	}
	if m.Thinking != nil {
		endpoint := endpointForKind(config, m.Provider)
		rawEndpoint := ""
		if endpoint != nil {
			rawEndpoint = *endpoint
		}
		provider, err := models.NewHTTPProvider(m.Provider, m.Model, models.NewSecret(""), rawEndpoint, "capability-check")
		if err != nil {
			return err
		}
		if m.Provider == models.OpenCode || m.Provider == models.OpenCodeGo {
			if plan := reasoningPlan(m.Provider, config.StateDir, m.Model); plan != nil {
				provider.SetReasoningPlan(plan)
			}
		} else if _, compatible := m.Provider.Endpoint(); compatible {
			provider.SetReasoningPlan(CompatibleReasoningPlan(m.Provider, config.StateDir, endpoint, m.Model))
		}
		if err := provider.SetReasoning(m.Thinking); err != nil {
			return err
		}
	}
	return nil
}

// DefaultModels are the ordered session defaults.
type DefaultModels struct {
	protocol.Closed
	Primary    *DefaultModel `json:"primary"`
	Secondary  *DefaultModel `json:"secondary"`
	Tertiary   *DefaultModel `json:"tertiary"`
	Quaternary *DefaultModel `json:"quaternary"`
	Quinary    *DefaultModel `json:"quinary"`
	Senary     *DefaultModel `json:"senary"`
	Septenary  *DefaultModel `json:"septenary"`
}

func (d *DefaultModels) slots() []**DefaultModel {
	return []**DefaultModel{&d.Primary, &d.Secondary, &d.Tertiary, &d.Quaternary, &d.Quinary, &d.Senary, &d.Septenary}
}

// RouteMut finds the route of provider and model.
func (d *DefaultModels) RouteMut(provider models.Kind, model string) *DefaultModel {
	for _, slot := range d.slots() {
		if *slot != nil && (*slot).Provider == provider && (*slot).Model == model {
			return *slot
		}
	}
	return nil
}

// Route is one named slot.
type DefaultRoute struct {
	Slot  string
	Route *DefaultModel
}

// Routes lists the present slots in order.
func (d DefaultModels) Routes() []DefaultRoute {
	names := []string{"primary", "secondary", "tertiary", "quaternary", "quinary", "senary", "septenary"}
	var out []DefaultRoute
	for i, slot := range []*DefaultModel{d.Primary, d.Secondary, d.Tertiary, d.Quaternary, d.Quinary, d.Senary, d.Septenary} {
		if slot != nil {
			out = append(out, DefaultRoute{names[i], slot})
		}
	}
	return out
}

// RoutesMut lists mutable routes in slot order.
func (d *DefaultModels) RoutesMut() []DefaultRoute {
	names := []string{"primary", "secondary", "tertiary", "quaternary", "quinary", "senary", "septenary"}
	var out []DefaultRoute
	for i, slot := range d.slots() {
		if *slot != nil {
			out = append(out, DefaultRoute{names[i], *slot})
		}
	}
	return out
}

// EffectiveDefaultModels resolves the session defaults.
func (c *Config) EffectiveDefaultModels() DefaultModels {
	if c.DefaultModels != nil {
		return *c.DefaultModels
	}
	if c.LaunchDefaultModels != nil {
		return *c.LaunchDefaultModels
	}
	out := DefaultModels{}
	if c.Provider != nil {
		thinking := c.ReasoningEffort
		out.Primary = &DefaultModel{Provider: *c.Provider, Model: c.ModelID(), Thinking: thinking}
	}
	if c.Fallback != nil {
		out.Secondary = &DefaultModel{Provider: c.Fallback.Provider, Model: c.Fallback.Model, Thinking: c.ReasoningEffort}
	}
	return out
}
