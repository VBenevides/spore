package models

import (
	"slices"
	"strings"
)

// ReasoningStyle is the provider wire shape of a reasoning model.
type ReasoningStyle uint8

// Wire shapes.
const (
	StyleResponses ReasoningStyle = iota
	StyleChat
	StyleDeepSeek
	StyleAnthropicAdaptive
	StyleAnthropicBudget
)

// ReasoningPlan is the supported levels and their provider values. A nil value
// in Map means that the level is not supported.
type ReasoningPlan struct {
	Supported               []ReasoningEffort
	Map                     map[ReasoningEffort]*string
	Style                   ReasoningStyle
	SupportsReasoningEffort bool
}

func level(name string) (ReasoningEffort, bool) {
	if name == "off" {
		return EffortNone, true
	}
	index := slices.Index(effortNames, name)
	return ReasoningEffort(max(index, 0)), index >= 0
}

// PlanFromCatalog returns a plan only for a reasoning model.
func PlanFromCatalog(kind Kind, model CatalogModel, responses bool) (ReasoningPlan, bool) {
	if !model.Reasoning {
		return ReasoningPlan{}, false
	}
	style := StyleChat
	switch {
	case model.ThinkingFormat != nil && *model.ThinkingFormat == "deepseek":
		style = StyleDeepSeek
	case responses:
		style = StyleResponses
	case kind == Anthropic || kind == Claude:
		style = StyleAnthropicBudget
		if model.ForceAdaptiveThinking {
			style = StyleAnthropicAdaptive
		}
	}
	levels := map[ReasoningEffort]*string{}
	// "off" sorts after "none", so it wins when a map has both.
	keys := make([]string, 0, len(model.ThinkingLevelMap))
	for key := range model.ThinkingLevelMap {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	for _, key := range keys {
		if effort, ok := level(key); ok {
			levels[effort] = model.ThinkingLevelMap[key]
		}
	}
	var supported []ReasoningEffort
	for effort := EffortNone; effort <= EffortMax; effort++ {
		value, mapped := levels[effort]
		if mapped && value != nil || !mapped && effort != EffortXHigh && effort != EffortMax {
			supported = append(supported, effort)
		}
	}
	return ReasoningPlan{supported, levels, style, model.SupportsReasoningEffort}, true
}

// PlanFromDiscovery uses the advertised list. Without a list it uses the
// default levels.
func PlanFromDiscovery(modelID string, efforts []string) ReasoningPlan {
	var supported []ReasoningEffort
	if len(efforts) == 0 {
		supported = []ReasoningEffort{EffortNone, EffortMinimal, EffortLow, EffortMedium, EffortHigh}
	}
	for _, name := range efforts {
		if effort, ok := level(name); ok && !slices.Contains(supported, effort) {
			supported = append(supported, effort)
		}
	}
	slices.Sort(supported)
	style := StyleChat
	if strings.Contains(strings.ToLower(modelID), "deepseek") {
		style = StyleDeepSeek
	}
	return ReasoningPlan{supported, map[ReasoningEffort]*string{}, style, true}
}

// SupportedText lists the levels for an error message.
func (p ReasoningPlan) SupportedText() string {
	names := make([]string, len(p.Supported))
	for i, effort := range p.Supported {
		names[i] = effort.String()
	}
	return strings.Join(names, ", ")
}

// Wire is the provider value of a level. Off uses "none" unless the catalog
// omits it.
func (p ReasoningPlan) Wire(effort ReasoningEffort) (string, bool) {
	if effort == EffortNone {
		if value, ok := p.OffWire(); ok {
			return value, true
		}
		return "none", !p.OffOmitted()
	}
	value, mapped := p.Map[effort]
	switch {
	case !mapped:
		return effort.String(), true
	case value == nil:
		return "", false
	}
	return *value, true
}

// OffWire is the explicit off value of the catalog.
func (p ReasoningPlan) OffWire() (string, bool) {
	if value := p.Map[EffortNone]; value != nil {
		return *value, true
	}
	return "", false
}

// OffOmitted reports that the provider receives no thinking field.
func (p ReasoningPlan) OffOmitted() bool {
	value, mapped := p.Map[EffortNone]
	return mapped && value == nil
}
