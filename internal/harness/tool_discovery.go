// Immutable session catalogs expose schemas, never execution authority.
package harness

import (
	"context"
	"encoding/json/jsontext"
	"slices"
	"sort"
	"strings"
	"sync/atomic"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/sandbox"
	"golang.org/x/text/cases"
	"golang.org/x/text/language"
)

type deferredTool struct {
	inner  agent.Tool
	schema models.ToolDefinition
	loaded atomic.Bool
}

func cloneToolDefinition(schema models.ToolDefinition) models.ToolDefinition {
	schema.Parameters = schema.Parameters.Clone()
	return schema
}
func (d *deferredTool) validate() error {
	if !jsonEqual(mustJSON(d.inner.Definition()), mustJSON(d.schema)) {
		d.loaded.Store(false)
		return questionDenied("tool schema changed; rebuild the session catalog")
	}
	return nil
}
func (d *deferredTool) Definition() models.ToolDefinition { return cloneToolDefinition(d.schema) }
func (d *deferredTool) Exposed() bool                     { return d.loaded.Load() }
func (d *deferredTool) ResetSession() {
	d.loaded.Store(false)
	if inner, ok := d.inner.(agent.SessionResetter); ok {
		inner.ResetSession()
	}
}
func (d *deferredTool) Screen() (models.ImagePart, bool) {
	if inner, ok := d.inner.(agent.ScreenTool); ok {
		return inner.Screen()
	}
	return models.ImagePart{}, false
}
func (d *deferredTool) ReadOnly() bool { return d.inner.ReadOnly() }
func (d *deferredTool) NormalizeArguments(args jsontext.Value) (jsontext.Value, error) {
	if !d.Exposed() {
		return nil, questionDenied("tool schema has not been loaded for this session")
	}
	if err := d.validate(); err != nil {
		return nil, err
	}
	if normalizer, ok := d.inner.(agent.ArgumentNormalizer); ok {
		return normalizer.NormalizeArguments(args)
	}
	return args, nil
}
func (d *deferredTool) PromptSnippet() string {
	if inner, ok := d.inner.(agent.Snippeter); ok {
		return inner.PromptSnippet()
	}
	return ""
}
func (d *deferredTool) Execute(ctx context.Context, args jsontext.Value, environment sandbox.Environment) (string, error) {
	if !d.Exposed() {
		return "", questionDenied("tool schema has not been loaded for this session")
	}
	if err := d.validate(); err != nil {
		return "", err
	}
	return d.inner.Execute(ctx, args, environment)
}

type toolDiscovery struct {
	catalog   map[string]*deferredTool
	names     []string
	resources *Resources
}

const toolDiscoveryDescription = `Discover deferred tool schemas or host-selected skills, prompt templates, and reference content. Set type to Tool or Resource and supply exactly one non-null query or load. An empty query lists up to 20 entries. Search one case-insensitive substring of a name or description, then load an exact returned name. Tool excludes eager schemas already advertised and includes loaded deferred schemas. A match does not load or execute anything. Resource loading returns text, never executes templates, and preserves skill invocation and file-trust restrictions. To read an additional skill reference, use Resource with load="skill-name/relative/path". Required references are included with the skill. For internet research, prefer enabled web_search for search terms and direct public HTTPS URL lookup over shell HTTP commands such as curl. Discover its schema with type=Tool before declaring it unavailable. Discovery never enables disabled tools, grants execution permission, or bypasses network policy. If access is disabled or denied, report the limitation instead of trying another network path. An empty Tool result does not mean no native tools exist. Use up to 3 queries with different single substrings when a tool search misses.`

func (*toolDiscovery) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "discover_resources", Description: toolDiscoveryDescription, Parameters: jsontext.Value(`{"type":"object","required":["type"],"properties":{"type":{"type":"string","enum":["Tool","Resource"]},"query":{"type":["string","null"],"maxLength":128,"description":"One name or description substring. Empty lists up to 20 entries. Supply query or load, not both."},"load":{"type":["string","null"],"minLength":1,"maxLength":2048,"description":"Exact returned name, or skill-name/relative/path for a reference. Tool names are limited to 128 bytes."}},"additionalProperties":false}`)}
}
func (*toolDiscovery) ReadOnly() bool { return true }
func (d *toolDiscovery) Execute(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error) {
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	args, ok := parseObject(arguments)
	if !ok {
		return "", questionDenied("discovery arguments must be an object")
	}
	kind, ok := objectString(args, "type")
	if !ok || kind != "Tool" && kind != "Resource" {
		return "", questionDenied("type must be Tool or Resource")
	}
	for key := range args {
		if key != "type" && key != "query" && key != "load" {
			return "", questionDenied("unknown discovery field")
		}
	}
	queryValue, loadValue := args["query"], args["load"]
	hasQuery := len(queryValue) > 0 && queryValue.Kind() != 'n'
	hasLoad := len(loadValue) > 0 && loadValue.Kind() != 'n'
	if hasQuery == hasLoad {
		return "", questionDenied("provide exactly one non-null query or load")
	}
	if kind == "Resource" && d.resources == nil {
		return "", resourceDenied("resource loading is disabled")
	}
	if hasLoad {
		name, ok := valueString(loadValue)
		if !ok || name == "" || len(name) > 2048 || kind == "Tool" && len(name) > 128 {
			return "", questionDenied("invalid load identity")
		}
		if kind == "Resource" {
			action := "load"
			if strings.Contains(name, "/") {
				action = "reference"
			}
			return d.resources.Execute(ctx, mustJSON(map[string]any{"action": action, "name": name}), environment)
		}
		tool := d.catalog[name]
		if tool == nil {
			return "", questionDenied("unknown or disabled tool")
		}
		if err := tool.validate(); err != nil {
			return "", err
		}
		schema := mustJSON(tool.Definition())
		if len(schema) > 16000 {
			return "", questionDenied("tool schema exceeds discovery budget")
		}
		tool.loaded.Store(true)
		return string(schema), nil
	}
	query, ok := valueString(queryValue)
	if !ok || len(query) > 128 {
		return "", questionDenied("invalid search query")
	}
	lower := cases.Lower(language.Und)
	query = lower.String(query)
	results := []map[string]any{}
	if kind == "Resource" {
		catalog, err := d.resources.catalog()
		if err != nil {
			return "", err
		}
		for _, entry := range catalog {
			if !entry.modelInvocable() || !strings.Contains(lower.String(entry.name), query) && !strings.Contains(lower.String(entry.description), query) {
				continue
			}
			results = append(results, map[string]any{"name": entry.name, "kind": entry.kind, "description": entry.description})
			if len(results) == 20 {
				break
			}
		}
		return string(mustJSON(map[string]any{"results": results, "limit": 20, "catalog_scope": "host-selected resources", "type": kind})), nil
	}
	for _, name := range d.names {
		tool := d.catalog[name]
		definition := tool.Definition()
		if !strings.Contains(lower.String(name), query) && !strings.Contains(lower.String(definition.Description), query) {
			continue
		}
		results = append(results, map[string]any{"name": name, "description": agent.ToolDescription(tool), "loaded": tool.Exposed()})
		if len(results) == 20 {
			break
		}
	}
	return string(mustJSON(map[string]any{"results": results, "limit": 20, "catalog_scope": "current session only", "type": kind})), nil
}

// ConfigureToolDiscovery freezes the selected schemas and appends the discovery
// tool. The host still decides which tools are enabled and authorizes every call.
func ConfigureToolDiscovery(tools []agent.Tool, names []string, resources *Resources) ([]agent.Tool, error) {
	selected := map[string]bool{}
	for _, name := range names {
		selected[name] = true
	}
	if len(names) > 32 || len(selected) != len(names) || selected["discover_resources"] || selected["discover_tools"] || selected["resources"] {
		return nil, questionDenied("invalid deferred tool selection")
	}
	catalog := map[string]*deferredTool{}
	output := make([]agent.Tool, 0, len(tools)+1)
	seen := map[string]bool{}
	for _, tool := range tools {
		definition := tool.Definition()
		if seen[definition.Name] || definition.Name == "discover_resources" || definition.Name == "discover_tools" || definition.Name == "resources" {
			return nil, questionDenied("conflicting discovery tool identity")
		}
		seen[definition.Name] = true
		if selected[definition.Name] {
			if len(mustJSON(definition)) > 16000 {
				return nil, questionDenied("deferred schema exceeds budget")
			}
			deferred := &deferredTool{inner: tool, schema: cloneToolDefinition(definition)}
			catalog[definition.Name] = deferred
			output = append(output, deferred)
		} else {
			output = append(output, tool)
		}
	}
	if len(catalog) != len(selected) {
		return nil, questionDenied("unknown or disabled deferred tool")
	}
	ordered := slices.Clone(names)
	sort.Strings(ordered)
	output = append(output, &toolDiscovery{catalog: catalog, names: ordered, resources: resources})
	return output, nil
}
