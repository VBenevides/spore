package protocol

import (
	"slices"
	"strings"
)

// LoginKind is the set of login routes of a provider.
type LoginKind uint8

// Login kinds.
const (
	LoginSubscription LoginKind = 1 << iota
	LoginAPIKey
	LoginBoth = LoginSubscription | LoginAPIKey
)

// Subscription reports whether the provider has a subscription route.
func (k LoginKind) Subscription() bool { return k&LoginSubscription != 0 }

// APIKey reports whether the provider has an API-key route.
func (k LoginKind) APIKey() bool { return k&LoginAPIKey != 0 }

// Provider is one entry of the provider catalog.
type Provider struct {
	Name  string
	Login LoginKind
}

// EndpointPrefix starts the route name of an OpenAI-compatible endpoint.
const EndpointPrefix = "oapi_"

// Providers lists every provider in menu order.
var Providers = []Provider{
	{"codex", LoginSubscription},
	{"claude", LoginSubscription},
	{"openai", LoginAPIKey},
	{"openai-compatible", LoginAPIKey},
	{"anthropic", LoginAPIKey},
	{"commandcode", LoginAPIKey},
	{"commandcode-sub", LoginSubscription},
	{"opencode", LoginAPIKey},
	{"opencode-go", LoginBoth},
}

// ValidEndpointName reports whether name is safe to show, store, and route.
func ValidEndpointName(name string) bool {
	return isASCIIName(name, 32) && name == strings.ToLower(name)
}

// KnownProvider reports whether name is a provider or a configured endpoint.
func KnownProvider(name string) bool {
	if slices.ContainsFunc(Providers, func(p Provider) bool { return p.Name == name }) {
		return true
	}
	endpoint, ok := strings.CutPrefix(name, EndpointPrefix)
	return ok && ValidEndpointName(endpoint)
}

// ExtensionNames is the closed catalog of optional host executables.
var ExtensionNames = []string{"typst", "ouro", "browser"}

// ExtensionDescription describes a catalog entry.
func ExtensionDescription(name string) string {
	switch name {
	case "typst":
		return "Generate PDF documents from Typst templates."
	case "ouro":
		return "Run code analysis and quality checks."
	case "browser":
		return "Headless browser for the browser_use tool."
	}
	return ""
}

// ExtensionPreferences selects the extensions that Spore provisions.
type ExtensionPreferences struct {
	Typst bool `json:"typst" wire:"default"`
	Ouro  bool `json:"ouro" wire:"default"`
	// Browser is a large download, so it is installed only on request.
	Browser bool `json:"browser,omitzero" wire:"default"`
}

// DefaultExtensionPreferences enables the small extensions.
func DefaultExtensionPreferences() ExtensionPreferences {
	return ExtensionPreferences{Typst: true, Ouro: true}
}

// UnmarshalJSON applies the defaults to absent fields.
func (p *ExtensionPreferences) UnmarshalJSON(data []byte) error {
	value := struct {
		Closed
		Typst   bool `json:"typst" wire:"default"`
		Ouro    bool `json:"ouro" wire:"default"`
		Browser bool `json:"browser" wire:"default"`
	}{Typst: true, Ouro: true}
	if err := Decode(data, &value); err != nil {
		return err
	}
	*p = ExtensionPreferences{value.Typst, value.Ouro, value.Browser}
	return nil
}

// Enabled reports whether the named extension is enabled.
func (p ExtensionPreferences) Enabled(name string) bool {
	return name == "typst" && p.Typst || name == "ouro" && p.Ouro || name == "browser" && p.Browser
}
