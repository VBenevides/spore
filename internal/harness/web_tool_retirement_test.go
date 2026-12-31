package harness

import (
	"encoding/json/v2"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestWebSearchReplacesURLContext(t *testing.T) {
	tool := NewWeb(true)
	definition := tool.Definition()
	if definition.Name != "web_search" || strings.Contains(toolDiscoveryDescription, "url_context") {
		t.Fatal("retired web tool remains advertised")
	}
	for _, want := range []string{"directly fetch", "public HTTPS URL", "query"} {
		if !strings.Contains(definition.Description, want) {
			t.Errorf("web_search description lacks %q", want)
		}
	}
	var schema struct {
		Properties map[string]struct {
			Description string   `json:"description"`
			Examples    []string `json:"examples"`
		} `json:"properties"`
		Required []string `json:"required"`
	}
	must(t, json.Unmarshal(definition.Parameters, &schema))
	if len(schema.Properties) != 1 || !slices.Equal(schema.Required, []string{"query"}) || !strings.Contains(schema.Properties["query"].Description, "HTTPS URL") || len(schema.Properties["query"].Examples) != 2 {
		t.Fatal(string(definition.Parameters))
	}
	if slices.Contains(protocol.ToolChoices, "url_context") {
		t.Fatal("retired tool remains in Settings")
	}
	configured, err := ConfigureToolDiscovery([]agent.Tool{tool}, []string{"web_search"}, nil)
	must(t, err)
	discovery := configured[len(configured)-1]
	result, err := discovery.Execute(t.Context(), []byte(`{"type":"Tool","query":"url_context"}`), nil)
	must(t, err)
	if !strings.Contains(result, `"results":[]`) {
		t.Fatal("retired tool remains discoverable", result)
	}
	if _, err := discovery.Execute(t.Context(), []byte(`{"type":"Tool","load":"url_context"}`), nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("retired tool schema can be loaded", err)
	}
}

func TestRemovedURLContextSettingsRemainLoadable(t *testing.T) {
	for _, text := range []string{
		`{"tools":["read","url_context"],"deferred_tools":["url_context"]}`,
		`{"tools":["url_context"],"deferred_tools":["url_context"]}`,
		`{"tools":["read","web_search","url_context"],"deferred_tools":["url_context"]}`,
	} {
		config := mustLoad(t, text)
		if slices.Contains(config.Tools, "url_context") || slices.Contains(config.DeferredTools, "url_context") {
			t.Fatal("retired entry survived loading", text)
		}
		if slices.Contains(config.Tools, "web_search") != strings.Contains(text, `"web_search"`) {
			t.Fatal("migration changed web_search enablement", text)
		}
		for _, name := range config.EffectiveDeferredTools() {
			if !slices.Contains(config.EffectiveTools(), name) {
				t.Fatal("retired entry stranded discovery", name)
			}
		}
	}
	config := DefaultConfig()
	config.Tools, config.DeferredTools = []string{"read", "url_context"}, []string{"url_context"}
	updated, err := updatedSettingsConfig(&config, settingsUpdate(t, 0, map[string]any{"web_network": false}))
	must(t, err)
	if updated.WebNetwork || !slices.Equal(updated.Tools, []string{"read"}) || len(updated.DeferredTools) != 0 {
		t.Fatal("could not save unrelated settings with a retired entry")
	}
}
