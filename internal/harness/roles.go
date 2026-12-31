// Named model roles. A role is an explicit provider/model route.
package harness

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Role bounds and messages.
const (
	MaxRoles           = 9
	MaxModelChars      = 256
	InvalidRole        = "model role must be general, default, smol, slow, plan, commit, vision, task, or advisor"
	InvalidAssignment  = "model role assignment must be ROLE=provider/model"
	InvalidRoleRoute   = "model role route must be provider/model or an object with provider and model"
	InvalidRoleModel   = "model role model must be 1 to 256 non-control characters"
	InvalidRoleCount   = "at most 9 model roles may be configured"
	InvalidRoleSource  = "model role source must be current or a default model slot, without a route for the role"
	InvalidPrewalk     = "prewalk must be off, auto, or on"
	InvalidPrewalkRole = "prewalk_into requires a configured model role"
	InvalidAdvisorRole = "advisor role requires a configured model role"
)

// Role is a model role identity.
type Role string

// Roles.
const (
	RoleGeneral Role = "general"
	RoleDefault Role = "default"
	RoleSmol    Role = "smol"
	RoleSlow    Role = "slow"
	RolePlan    Role = "plan"
	RoleCommit  Role = "commit"
	RoleVision  Role = "vision"
	RoleTask    Role = "task"
	RoleAdvisor Role = "advisor"
)

// AllRoles lists every role.
var AllRoles = []Role{RoleGeneral, RoleDefault, RoleSmol, RoleSlow, RolePlan, RoleCommit, RoleVision, RoleTask, RoleAdvisor}

// MarshalJSON writes the role name.
func (r Role) MarshalJSON() ([]byte, error) {
	return json.Marshal(string(r), json.Deterministic(true))
}

// UnmarshalJSON reads a known role name.
func (r *Role) UnmarshalJSON(data []byte) error {
	var text string
	if json.Unmarshal(data, &text) != nil {
		return errors.New(InvalidRole)
	}
	role, err := ParseRole(text)
	if err != nil {
		return err
	}
	*r = role
	return nil
}

// ParseRole reads a role name.
func ParseRole(value string) (Role, error) {
	for _, role := range AllRoles {
		if string(role) == value {
			return role, nil
		}
	}
	return "", errors.New(InvalidRole)
}

// ParseProviderName reads a provider route name.
func ParseProviderName(value string) (models.Kind, bool) { return models.ParseKind(value) }

// ProviderName returns the wire and catalog name.
func ProviderName(provider models.Kind) string { return string(provider) }

// RoleRoute is one provider and model pair.
type RoleRoute struct {
	Provider models.Kind
	Model    string
}

// ParseRoleRoute reads the compact provider/model form and validates the model.
func ParseRoleRoute(value string) (RoleRoute, error) {
	route, err := parseRoleRouteShape(value)
	if err != nil {
		return RoleRoute{}, err
	}
	if err := route.ValidateRoleRoute(); err != nil {
		return RoleRoute{}, err
	}
	return route, nil
}

func parseRoleRouteShape(value string) (RoleRoute, error) {
	providerName, model, found := strings.Cut(value, "/")
	if !found {
		return RoleRoute{}, errors.New(InvalidRoleRoute)
	}
	provider, ok := ParseProviderName(providerName)
	if !ok {
		return RoleRoute{}, errors.New(InvalidRoleRoute)
	}
	return RoleRoute{provider, model}, nil
}

// ValidateRoleRoute checks the model identity.
func (r RoleRoute) ValidateRoleRoute() error {
	if r.Model == "" || utf8.RuneCountInString(r.Model) > MaxModelChars {
		return errors.New(InvalidRoleModel)
	}
	for _, rn := range r.Model {
		if unicode.IsControl(rn) || unicode.IsSpace(rn) {
			return errors.New(InvalidRoleModel)
		}
	}
	return nil
}

// Label is the compact provider/model form.
func (r RoleRoute) Label() string { return ProviderName(r.Provider) + "/" + r.Model }

type rawRoleRoute struct {
	protocol.Closed
	Provider string `json:"provider"`
	Model    string `json:"model"`
}

type routeWire struct {
	Provider models.Kind `json:"provider"`
	Model    string      `json:"model"`
}

// MarshalJSON writes the object form.
func (r RoleRoute) MarshalJSON() ([]byte, error) {
	return json.Marshal(routeWire(r), json.Deterministic(true))
}

// UnmarshalJSON reads the string or object form.
func (r *RoleRoute) UnmarshalJSON(data []byte) error {
	trimmed := bytes.TrimSpace(data)
	if len(trimmed) > 0 && trimmed[0] == '"' {
		var text string
		if json.Unmarshal(trimmed, &text) != nil {
			return errors.New(InvalidRoleRoute)
		}
		route, err := parseRoleRouteShape(text)
		if err != nil {
			return err
		}
		*r = route
		return nil
	}
	var raw rawRoleRoute
	if protocol.Decode(trimmed, &raw) != nil {
		return errors.New(InvalidRoleRoute)
	}
	provider, ok := ParseProviderName(raw.Provider)
	if !ok {
		return errors.New(InvalidRoleRoute)
	}
	*r = RoleRoute{provider, raw.Model}
	return nil
}

// Prewalk mode.
type Prewalk string

// Prewalk modes.
const (
	PrewalkOff  Prewalk = "off"
	PrewalkAuto Prewalk = "auto"
	PrewalkOn   Prewalk = "on"
)

// MarshalJSON writes the prewalk name.
func (p Prewalk) MarshalJSON() ([]byte, error) {
	return json.Marshal(string(p), json.Deterministic(true))
}

// UnmarshalJSON reads a prewalk mode.
func (p *Prewalk) UnmarshalJSON(data []byte) error {
	var text string
	if json.Unmarshal(data, &text) != nil {
		return errors.New(InvalidPrewalk)
	}
	mode, err := ParsePrewalk(text)
	if err != nil {
		return err
	}
	*p = mode
	return nil
}

// ParsePrewalk reads a prewalk mode.
func ParsePrewalk(value string) (Prewalk, error) {
	switch Prewalk(value) {
	case PrewalkOff, PrewalkAuto, PrewalkOn:
		return Prewalk(value), nil
	}
	return "", errors.New(InvalidPrewalk)
}

// Advisor is a passive role configuration.
type Advisor struct {
	protocol.Closed
	Enabled bool `json:"enabled" wire:"default"`
	Role    Role `json:"role" wire:"default"`
}

func defaultAdvisor() Advisor { return Advisor{Enabled: false, Role: RoleDefault} }

// RoleTable resolves effective routes.
type RoleTable struct {
	routes       map[Role]RoleRoute
	defaultRoute RoleRoute
}

// NewRoleTable resolves configured roles.
func NewRoleTable(config *Config) RoleTable {
	if config.PinnedModel != nil {
		return RoleTable{routes: map[Role]RoleRoute{}, defaultRoute: *config.PinnedModel}
	}
	routes := map[Role]RoleRoute{}
	for name, route := range config.Roles {
		if role, err := ParseRole(name); err == nil {
			routes[role] = route
		}
	}
	var defaultRoute RoleRoute
	if config.Model != nil {
		provider := models.Codex
		if config.Provider != nil {
			provider = *config.Provider
		}
		defaultRoute = RoleRoute{provider, *config.Model}
	} else if route, ok := routes[RoleDefault]; ok {
		defaultRoute = route
	} else {
		provider := models.Codex
		if config.Provider != nil {
			provider = *config.Provider
		}
		defaultRoute = RoleRoute{provider, config.ModelID()}
	}
	return RoleTable{routes: routes, defaultRoute: defaultRoute}
}

// Resolve gives the effective route for a role.
func (t RoleTable) Resolve(role Role) RoleRoute {
	if role == RoleDefault {
		return t.defaultRoute
	}
	if role == RoleGeneral || role == RoleSmol || role == RoleSlow || role == RolePlan || role == RoleVision || role == RoleAdvisor {
		if route, ok := t.routes[role]; ok {
			return route
		}
		return t.defaultRoute
	}
	if role == RoleTask || role == RoleCommit {
		if route, ok := t.routes[role]; ok {
			return route
		}
		if route, ok := t.routes[RoleSmol]; ok {
			return route
		}
	}
	return t.defaultRoute
}

// Explicit reports a route stored for the role.
func (t RoleTable) Explicit(role Role) bool {
	_, ok := t.routes[role]
	return ok
}

// DefaultRoute is the default route.
func (t RoleTable) DefaultRoute() RoleRoute { return t.defaultRoute }

// RoleValue is the saved choice of one role row.
func RoleValue(config *Config, key string) string {
	name, ok := strings.CutPrefix(key, "roles.")
	if !ok {
		name = key
	}
	if route, ok := config.Roles[name]; ok {
		return route.Label()
	}
	if source, ok := config.RoleSources[name]; ok {
		return source
	}
	return protocol.RoleSources(key)[0]
}

// RoleConfigured reports an explicit configured role.
func RoleConfigured(config *Config, role Role) bool {
	if role == RoleDefault {
		return true
	}
	for name := range config.Roles {
		if parsed, err := ParseRole(name); err == nil && parsed == role {
			return true
		}
	}
	for name := range config.RoleSources {
		if parsed, err := ParseRole(name); err == nil && parsed == role {
			return true
		}
	}
	return false
}

// ValidateRoles checks role names, routes and opt-in role references.
func ValidateRoles(config *Config) error {
	if len(config.Roles) > MaxRoles {
		return errors.New(InvalidRoleCount)
	}
	seen := map[Role]bool{}
	for name, route := range config.Roles {
		role, err := ParseRole(name)
		if err != nil {
			return errors.New(InvalidRole)
		}
		if seen[role] {
			return errors.New(InvalidRole)
		}
		seen[role] = true
		if err := route.ValidateRoleRoute(); err != nil {
			return err
		}
	}
	for name, source := range config.RoleSources {
		role, err := ParseRole(name)
		if err != nil {
			return errors.New(InvalidRole)
		}
		key := fmt.Sprintf("roles.%s", role)
		if _, hasRoute := config.Roles[name]; hasRoute || !slices.Contains(protocol.RoleSources(key), source) {
			return errors.New(InvalidRoleSource)
		}
	}
	if config.Prewalk != PrewalkOff && !RoleConfigured(config, config.PrewalkInto) {
		return errors.New(InvalidPrewalkRole)
	}
	if config.Advisor.Enabled && !RoleConfigured(config, config.Advisor.Role) {
		return errors.New(InvalidAdvisorRole)
	}
	return nil
}
