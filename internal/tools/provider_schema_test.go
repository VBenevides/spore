package tools

import (
	"encoding/json/v2"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

// Exercise real built-in definitions, not the minimal tools in model fixtures.
func TestBuiltinSchemasOnRejectingProviderRoutes(t *testing.T) {
	for _, kind := range []models.Kind{models.Claude, models.Anthropic, models.CommandCode, models.CommandCodeSub} {
		t.Run(string(kind), func(t *testing.T) {
			provider, err := models.NewHTTPProvider(kind, "test-model", models.Secret{}, "", "")
			if err != nil {
				t.Fatal(err)
			}
			request := models.Request{System: "test", MaxOutputTokens: 64}
			for _, tool := range Builtins() {
				request.Tools = append(request.Tools, tool.Definition())
			}
			payload, err := provider.Payload(request)
			if err != nil {
				t.Fatal(err)
			}
			var body map[string]any
			if err := json.Unmarshal(payload, &body); err != nil {
				t.Fatal(err)
			}
			if kind == models.CommandCodeSub {
				body = body["params"].(map[string]any)
			}
			tools := body["tools"].([]any)
			if len(tools) != len(request.Tools) {
				t.Fatal("missing built-in definitions")
			}
			for _, item := range tools {
				tool := item.(map[string]any)
				schema := tool["input_schema"]
				if kind == models.CommandCode {
					tool = tool["function"].(map[string]any)
					schema = tool["parameters"]
				}
				root := schema.(map[string]any)
				if root["type"] != "object" {
					t.Errorf("%s: root must be an object", tool["name"])
				}
				for _, keyword := range []string{"anyOf", "oneOf", "allOf"} {
					if _, found := root[keyword]; found {
						t.Errorf("%s: provider-rejected root keyword %s", tool["name"], keyword)
					}
				}
			}
		})
	}
}
