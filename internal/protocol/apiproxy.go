package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"unicode"
)

// ProxyKeys are the settings keys of the API proxy.
var ProxyKeys = []string{
	"api_proxy.port",
	"api_proxy.provider_model",
	"api_proxy.reasoning_level",
	"api_proxy.compatibility",
	"api_proxy.max_body_bytes",
}

// Choices of the text settings of the API proxy.
var (
	ReasoningChoices     = []string{"default", "none", "minimal", "low", "medium", "high", "xhigh", "max"}
	CompatibilityChoices = []string{"auto", "openai", "anthropic", "both"}
)

// ProxyAction is one API proxy operation. Only "set" has changes.
type ProxyAction struct {
	Action  string                    `json:"action"`
	Changes map[string]jsontext.Value `json:"changes,omitzero" wire:"default"`
}

// UnmarshalJSON accepts changes only for "set".
func (a *ProxyAction) UnmarshalJSON(data []byte) error {
	var members map[string]jsontext.Value
	if err := json.Unmarshal(data, &members); err != nil {
		return err
	}
	var action string
	if err := json.Unmarshal(members["action"], &action); err != nil {
		return errors.New(`missing field "action"`)
	}
	switch action {
	case "status", "log", "enable", "disable":
		*a = ProxyAction{Action: action}
		return nil
	case "set":
		if len(members) != 2 || members["changes"].Kind() != '{' {
			return errors.New(`"set" needs only "changes"`)
		}
		var changes map[string]jsontext.Value
		if err := json.Unmarshal(members["changes"], &changes); err != nil {
			return err
		}
		*a = ProxyAction{action, changes}
		return nil
	}
	return fmt.Errorf("unknown variant %q", action)
}

// ParseProxyAction reads slash-command arguments.
func ParseProxyAction(words []string) (ProxyAction, error) {
	usage := errors.New("usage: /api-proxy {set name=value...,status,log,enable,disable}")
	if len(words) == 0 {
		return ProxyAction{Action: "status"}, nil
	}
	if words[0] != "set" {
		if len(words) == 1 && slices.Contains([]string{"status", "log", "enable", "disable"}, words[0]) {
			return ProxyAction{Action: words[0]}, nil
		}
		return ProxyAction{}, usage
	}
	if len(words) == 1 {
		return ProxyAction{}, usage
	}
	changes := map[string]jsontext.Value{}
	for _, word := range words[1:] {
		name, text, ok := strings.Cut(word, "=")
		if !ok {
			return ProxyAction{}, errors.New("use name=value for each setting")
		}
		key := "api_proxy." + strings.ReplaceAll(name, "-", "_")
		if !slices.Contains(ProxyKeys, key) {
			return ProxyAction{}, errors.New("unknown API proxy setting")
		}
		var value jsontext.Value
		switch key {
		case "api_proxy.port", "api_proxy.max_body_bytes":
			bits, message := 16, "Invalid proxy port"
			if key == "api_proxy.max_body_bytes" {
				bits, message = 64, "Invalid body limit"
			}
			// Rust integer parsing accepts one leading plus sign.
			number, err := strconv.ParseUint(strings.TrimPrefix(text, "+"), 10, bits)
			if err != nil {
				return ProxyAction{}, errors.New(message)
			}
			value = jsontext.Value(strconv.FormatUint(number, 10))
		default:
			quoted, err := jsontext.AppendQuote(nil, text)
			if err != nil {
				return ProxyAction{}, errors.New("invalid API proxy setting")
			}
			value = quoted
		}
		if !validProxyValue(key, value) {
			return ProxyAction{}, errors.New("invalid API proxy setting")
		}
		if _, ok := changes[key]; ok {
			return ProxyAction{}, errors.New("duplicate API proxy setting")
		}
		changes[key] = value
	}
	return ProxyAction{"set", changes}, nil
}

// Limits of the request body setting.
const (
	MinBodyBytes = 1024
	MaxBodyBytes = 64 * 1024 * 1024
)

// ValidProxyRoute reports whether route is "current" or a known provider/model.
func ValidProxyRoute(route string) bool {
	if route == "current" {
		return true
	}
	provider, model, ok := strings.Cut(route, "/")
	return ok && len(route) <= 512 && KnownProvider(provider) && model != "" &&
		!strings.ContainsFunc(route, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) })
}

func validProxyValue(key string, value jsontext.Value) bool {
	switch key {
	case "api_proxy.port":
		return inRange(value, 1, 65535)
	case "api_proxy.provider_model":
		text, ok := stringValue(value)
		return ok && ValidProxyRoute(text)
	case "api_proxy.reasoning_level":
		return isOneOf(value, ReasoningChoices)
	case "api_proxy.compatibility":
		return isOneOf(value, CompatibilityChoices)
	case "api_proxy.max_body_bytes":
		return inRange(value, MinBodyBytes, MaxBodyBytes)
	}
	return false
}

// Family is the endpoint family that a client speaks.
type Family uint8

// Endpoint families.
const (
	FamilyOpenAI Family = iota
	FamilyAnthropic
)

// FamilyOf is the family of a provider.
func FamilyOf(provider string) Family {
	if provider == "anthropic" || provider == "claude" {
		return FamilyAnthropic
	}
	return FamilyOpenAI
}

// RouteFamily is the family of a route. An unknown route is OpenAI.
func RouteFamily(route string) Family {
	provider, _, ok := strings.Cut(route, "/")
	if !ok {
		return FamilyOpenAI
	}
	return FamilyOf(provider)
}

// Compatibility selects the endpoint families that the listener serves.
type Compatibility uint8

// Compatibility values. Auto follows the provider of the route.
const (
	CompatibilityAuto Compatibility = iota
	CompatibilityOpenAI
	CompatibilityAnthropic
	CompatibilityBoth
)

// String returns the setting value.
func (c Compatibility) String() string { return CompatibilityChoices[c] }

// MarshalText writes the setting value.
func (c Compatibility) MarshalText() ([]byte, error) { return enumText(CompatibilityChoices, c) }

// UnmarshalText reads the setting value.
func (c *Compatibility) UnmarshalText(b []byte) error { return parseEnum(CompatibilityChoices, b, c) }

// Serves reports whether the OpenAI and the Anthropic endpoints are served.
func (c Compatibility) Serves(family Family) (openai, anthropic bool) {
	switch c {
	case CompatibilityAuto:
		return family == FamilyOpenAI, family == FamilyAnthropic
	case CompatibilityOpenAI:
		return true, false
	case CompatibilityAnthropic:
		return false, true
	}
	return true, true
}

// ProxyConfig is the stored API proxy configuration.
type ProxyConfig struct {
	Port           uint16        `json:"port"`
	ProviderModel  string        `json:"provider_model"`
	ReasoningLevel string        `json:"reasoning_level"`
	Compatibility  Compatibility `json:"compatibility"`
	MaxBodyBytes   uint64        `json:"max_body_bytes"`
}

// DefaultProxyConfig is the configuration of a new installation.
func DefaultProxyConfig() ProxyConfig {
	return ProxyConfig{9001, "current", "default", CompatibilityAuto, 16 * 1024 * 1024}
}

// savedProxy reads the endpoint booleans of older files.
type savedProxy struct {
	Port            uint16         `json:"port" wire:"default"`
	ProviderModel   string         `json:"provider_model" wire:"default"`
	ReasoningLevel  string         `json:"reasoning_level" wire:"default"`
	Compatibility   *Compatibility `json:"compatibility"`
	MaxBodyBytes    uint64         `json:"max_body_bytes" wire:"default"`
	ChatCompletions *bool          `json:"chat_completions"`
	Responses       *bool          `json:"responses"`
	Messages        *bool          `json:"messages"`
}

func (savedProxy) closed() {}

// UnmarshalJSON reads a stored file and migrates the endpoint booleans.
func (c *ProxyConfig) UnmarshalJSON(data []byte) error {
	d := DefaultProxyConfig()
	saved := savedProxy{Port: d.Port, ProviderModel: d.ProviderModel, ReasoningLevel: d.ReasoningLevel, MaxBodyBytes: d.MaxBodyBytes}
	if err := Decode(data, &saved); err != nil {
		return err
	}
	*c = ProxyConfig{saved.Port, saved.ProviderModel, saved.ReasoningLevel, CompatibilityAuto, saved.MaxBodyBytes}
	// The second OpenAI switch counts only when the first one is present.
	var openai *bool
	if saved.ChatCompletions != nil {
		if *saved.ChatCompletions {
			openai = saved.ChatCompletions
		} else {
			openai = saved.Responses
		}
	}
	switch {
	case saved.Compatibility != nil:
		c.Compatibility = *saved.Compatibility
	case openai == nil || saved.Messages == nil:
	case *openai && *saved.Messages:
		c.Compatibility = CompatibilityBoth
	case *openai:
		c.Compatibility = CompatibilityOpenAI
	case *saved.Messages:
		c.Compatibility = CompatibilityAnthropic
	}
	return nil
}

// Validate checks the values.
func (c ProxyConfig) Validate() error {
	switch {
	case !slices.Contains(ReasoningChoices, c.ReasoningLevel):
		return errors.New("invalid API proxy reasoning level")
	case c.Port == 0:
		return errors.New("API proxy port must be between 1 and 65535")
	case !ValidProxyRoute(c.ProviderModel):
		return errors.New("API proxy route must be current or a known provider/model")
	case c.MaxBodyBytes < MinBodyBytes || c.MaxBodyBytes > MaxBodyBytes:
		return errors.New("API proxy body limit must be between 1 KiB and 64 MiB")
	}
	return nil
}
