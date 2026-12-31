package models

import (
	"errors"
	"strings"

	"github.com/VBenevides/spore/internal/protocol"
)

// Kind is a provider route. Its value is the wire and catalog name. A named
// OpenAI-compatible endpoint is "oapi_{name}".
type Kind string

// Provider routes.
const (
	OpenAI         Kind = "openai"
	Anthropic      Kind = "anthropic"
	Codex          Kind = "codex"
	Claude         Kind = "claude"
	OpenCode       Kind = "opencode"
	OpenCodeGo     Kind = "opencode-go"
	CommandCode    Kind = "commandcode"
	CommandCodeSub Kind = "commandcode-sub"
	// Compatible is the endpoint of configurations that have no endpoint name.
	Compatible Kind = protocol.EndpointPrefix + "local"
)

var kindAliases = map[string]Kind{
	"openai": OpenAI, "open_ai": OpenAI, "open-ai": OpenAI, "openai-compatible": Compatible,
	"anthropic": Anthropic, "codex": Codex, "claude": Claude, "opencode": OpenCode,
	"opencode-go": OpenCodeGo, "opencode_go": OpenCodeGo, "commandcode": CommandCode,
	"command_code": CommandCode, "commandcode-sub": CommandCodeSub, "commandcode_sub": CommandCodeSub,
}

// ParseKind reads a wire, catalog, or legacy name.
func ParseKind(name string) (Kind, bool) {
	if kind, ok := kindAliases[name]; ok {
		return kind, true
	}
	endpoint, ok := strings.CutPrefix(name, protocol.EndpointPrefix)
	if ok && protocol.ValidEndpointName(endpoint) {
		return Kind(name), true
	}
	return "", false
}

// MarshalText writes the stored form. "open_ai" is the form of older releases.
func (k Kind) MarshalText() ([]byte, error) {
	if k == OpenAI {
		return []byte("open_ai"), nil
	}
	return []byte(k), nil
}

// UnmarshalText reads any accepted name.
func (k *Kind) UnmarshalText(text []byte) error {
	kind, ok := ParseKind(string(text))
	if !ok {
		return errors.New("unknown provider")
	}
	*k = kind
	return nil
}

// Endpoint returns the name of a compatible endpoint.
func (k Kind) Endpoint() (string, bool) { return strings.CutPrefix(string(k), protocol.EndpointPrefix) }

// APIKeyVariable is the environment variable that holds the key. It is empty
// for a named endpoint, which must never receive the default endpoint key.
func (k Kind) APIKeyVariable() string {
	switch k {
	case OpenCode:
		return "OPENCODE_API_KEY"
	case OpenCodeGo:
		return "OPENCODE_GO_API_KEY"
	case CommandCode:
		return "COMMAND_CODE_API_KEY"
	case CommandCodeSub:
		return "COMMAND_CODE_SUB_API_KEY"
	case Compatible:
		return "OPENAI_COMPATIBLE_API_KEY"
	case OpenAI, Codex:
		return "OPENAI_API_KEY"
	case Anthropic, Claude:
		return "ANTHROPIC_API_KEY"
	}
	return ""
}

// BillingLabel names who bills the route.
func (k Kind) BillingLabel() string {
	switch k {
	case OpenCodeGo:
		return "Go subscription (API key)"
	case Codex, Claude, CommandCodeSub:
		return "subscription"
	}
	return "API billing"
}

// CredentialID is the account pool of the route.
func (k Kind) CredentialID() string {
	switch k {
	case OpenAI:
		return "openai-api"
	case Compatible:
		return "openai-compatible"
	case Anthropic:
		return "anthropic-api"
	}
	return string(k)
}

// Subscription reports whether the route uses a subscription login.
func (k Kind) Subscription() bool { return k == Codex || k == Claude }

// IsCommandCode reports whether the route uses the Command Code wire format.
func (k Kind) IsCommandCode() bool { return k == CommandCode || k == CommandCodeSub }

// SupportsDeviceLogin reports whether the route has a device-code login.
func (k Kind) SupportsDeviceLogin() bool { return k == OpenCodeGo }
