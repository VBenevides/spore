package models

import (
	"encoding/json/v2"
	"reflect"
	"testing"
)

// The direct parse of the bundled files gives what the strict decoder gives.
func TestBundledCatalogMatchesTheStrictDecoder(t *testing.T) {
	for name, raw := range map[string][]byte{
		"catalog": catalogJSON, "opencode-go": openCodeGoJSON, "commandcode": commandCodeJSON,
	} {
		var strict struct {
			Version int            `json:"version"`
			Models  []CatalogModel `json:"models"`
		}
		if err := json.Unmarshal(raw, &strict); err != nil {
			t.Fatal(name, err)
		}
		if direct := parseCatalog(raw); len(direct) == 0 || !reflect.DeepEqual(direct, strict.Models) {
			t.Fatal(name, "differs")
		}
	}
}

func TestParseCatalogDefaultsAndRejects(t *testing.T) {
	models := parseCatalog([]byte(`{"version":1,"models":[{"id":"a"},{"id":"b","supports_reasoning_effort":false}]}`))
	if !models[0].SupportsReasoningEffort || models[1].SupportsReasoningEffort {
		t.Fatal(models)
	}
	for _, raw := range []string{`{"version":2,"models":[]}`, `{`} {
		func() {
			defer func() {
				if recover() == nil {
					t.Fatal("accepted", raw)
				}
			}()
			parseCatalog([]byte(raw))
		}()
	}
}

func BenchmarkBundledCatalog(b *testing.B) {
	for b.Loop() {
		parseCatalog(catalogJSON)
		parseCatalog(openCodeGoJSON)
		parseCatalog(commandCodeJSON)
		parseCatalog(commandCodeJSON)
	}
}
