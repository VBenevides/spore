package models

import (
	_ "embed"
	"encoding/json/v2"
	"slices"
	"strings"
	"sync"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
)

// CatalogModel names one model, its limits, and its transport. It never holds
// an endpoint or a key.
type CatalogModel struct {
	protocol.Closed
	Provider                Kind               `json:"provider"`
	ID                      string             `json:"id"`
	Name                    string             `json:"name"`
	API                     string             `json:"api"`
	ContextTokens           uint               `json:"context_tokens"`
	OutputTokens            uint               `json:"output_tokens"`
	Reasoning               bool               `json:"reasoning" wire:"default"`
	ThinkingLevelMap        map[string]*string `json:"thinking_level_map" wire:"default"`
	ThinkingFormat          *string            `json:"thinking_format,omitzero"`
	ForceAdaptiveThinking   bool               `json:"force_adaptive_thinking,omitzero" wire:"default"`
	SupportsReasoningEffort bool               `json:"supports_reasoning_effort" wire:"default"`
}

// UnmarshalJSON reads one entry. Reasoning effort support defaults to true.
func (m *CatalogModel) UnmarshalJSON(data []byte) error {
	type plain CatalogModel
	value := plain{SupportsReasoningEffort: true}
	if err := protocol.Decode(data, &value); err != nil {
		return err
	}
	*m = CatalogModel(value)
	return nil
}

// Model limits that a runtime entry or a discovered model can have.
const (
	MaxModelIDChars = 128
	MinLimitTokens  = 1024
	MaxLimitTokens  = 10_000_000
)

// ValidModelID reports whether id is safe to show and send.
func ValidModelID(id string) bool {
	return id != "" && len(id) <= MaxModelIDChars && !strings.ContainsFunc(id, func(r rune) bool {
		return r <= ' ' || r > '~' || r == '"' || r == '\'' || r == '\\'
	})
}

// Tests pin the embedded catalogs to captured reference hashes.
var (
	//go:embed data/catalog.json
	catalogJSON []byte
	//go:embed data/opencode-go.json
	openCodeGoJSON []byte
	//go:embed data/commandcode.json
	commandCodeJSON []byte
)

// parseCatalog reads a bundled file. The files are part of the program, so a
// test checks them against the strict form of CatalogModel. That decoder costs
// several milliseconds at each start.
func parseCatalog(raw []byte) []CatalogModel {
	type plain CatalogModel // without the strict decoder
	var catalog struct {
		Version int `json:"version"`
		Models  []struct {
			plain
			// A missing member means true.
			SupportsReasoningEffort *bool `json:"supports_reasoning_effort"`
		} `json:"models"`
	}
	if err := json.Unmarshal(raw, &catalog); err != nil || catalog.Version != 1 {
		panic("invalid bundled catalog")
	}
	models := make([]CatalogModel, len(catalog.Models))
	for i, entry := range catalog.Models {
		models[i] = CatalogModel(entry.plain)
		models[i].SupportsReasoningEffort = entry.SupportsReasoningEffort == nil || *entry.SupportsReasoningEffort
	}
	return models
}

var bundled = sync.OnceValue(func() []CatalogModel {
	models := slices.Concat(parseCatalog(catalogJSON), parseCatalog(openCodeGoJSON), parseCatalog(commandCodeJSON))
	// The API and subscription routes serve the same models.
	for _, model := range parseCatalog(commandCodeJSON) {
		model.Provider = CommandCodeSub
		models = append(models, model)
	}
	return models
})

// MaxExtraModels bounds the runtime additions.
const MaxExtraModels = 1024

const (
	maxNameBytes  = 128
	maxFieldBytes = 64
	maxLevels     = 8
)

var levelNames = []string{"off", "none", "minimal", "low", "medium", "high", "xhigh", "max"}

var extraStore struct {
	sync.RWMutex
	models []CatalogModel
}

// ExtraModels returns the runtime additions in order.
func ExtraModels() []CatalogModel {
	extraStore.RLock()
	defer extraStore.RUnlock()
	return slices.Clone(extraStore.models)
}

// AllModels is the bundle and then the runtime additions.
func AllModels() []CatalogModel { return slices.Concat(bundled(), ExtraModels()) }

// FindModel looks in the bundle first.
func FindModel(provider Kind, id string) (CatalogModel, bool) {
	same := func(m CatalogModel) bool { return m.Provider == provider && m.ID == id }
	for _, models := range [][]CatalogModel{bundled(), ExtraModels()} {
		if i := slices.IndexFunc(models, same); i >= 0 {
			return models[i], true
		}
	}
	return CatalogModel{}, false
}

// A runtime entry never gives a route a transport that the bundle lacks.
func transportAllowed(provider Kind, api string) bool {
	switch provider {
	case Codex:
		return api == "openai-codex-responses"
	case Claude, Anthropic:
		return api == "anthropic-messages"
	case OpenAI:
		return api == "openai-responses" || api == "openai-completions"
	case OpenCodeGo:
		return api == "openai-chat"
	case CommandCode, CommandCodeSub:
		return api == "commandcode"
	}
	return false
}

func plainText(value string, limit int) bool {
	return value != "" && len(value) <= limit && !strings.ContainsFunc(value, unicode.IsControl)
}

// ValidCatalogModel reports whether an entry is safe to add at runtime.
func ValidCatalogModel(m CatalogModel) bool {
	if len(m.ThinkingLevelMap) > maxLevels {
		return false
	}
	for name, value := range m.ThinkingLevelMap {
		if !slices.Contains(levelNames, name) || value != nil && !plainText(*value, maxFieldBytes) {
			return false
		}
	}
	return ValidModelID(m.ID) && plainText(m.Name, maxNameBytes) && transportAllowed(m.Provider, m.API) &&
		m.ContextTokens >= MinLimitTokens && m.ContextTokens <= MaxLimitTokens &&
		m.OutputTokens >= 1 && m.OutputTokens <= m.ContextTokens &&
		(m.ThinkingFormat == nil || plainText(*m.ThinkingFormat, maxFieldBytes))
}

// ExtendCatalog adds valid new entries and returns their count. The bundle wins.
func ExtendCatalog(additions []CatalogModel) int {
	extraStore.Lock()
	defer extraStore.Unlock()
	added := 0
	for _, model := range additions {
		if len(extraStore.models) >= MaxExtraModels {
			break
		}
		same := func(m CatalogModel) bool { return m.Provider == model.Provider && m.ID == model.ID }
		if !ValidCatalogModel(model) || slices.ContainsFunc(bundled(), same) || slices.ContainsFunc(extraStore.models, same) {
			continue
		}
		extraStore.models = append(extraStore.models, model)
		added++
	}
	return added
}

// ReasoningLevels lists the levels of an entry in standard order. "off" is the
// same level as "none".
func ReasoningLevels(m CatalogModel) []string {
	levels := []string{}
	if !m.Reasoning {
		return levels
	}
	for _, name := range effortNames {
		value, mapped := m.ThinkingLevelMap[name]
		if !mapped && name == "none" {
			value, mapped = m.ThinkingLevelMap["off"]
		}
		if mapped && value != nil || !mapped && name != "xhigh" && name != "max" {
			levels = append(levels, name)
		}
	}
	return levels
}

// Limits is the catalog limits and transport of a model.
type Limits struct {
	ContextTokens uint
	OutputTokens  uint
	API           string
}

// ModelLimits returns the limits of a known model.
func ModelLimits(provider Kind, id string) (Limits, bool) {
	m, ok := FindModel(provider, id)
	return Limits{m.ContextTokens, m.OutputTokens, m.API}, ok
}

// IsBundledModel reports whether the reviewed bundle holds the model. Runtime
// additions do not count.
func IsBundledModel(provider Kind, id string) bool {
	return slices.ContainsFunc(bundled(), func(m CatalogModel) bool { return m.Provider == provider && m.ID == id })
}
