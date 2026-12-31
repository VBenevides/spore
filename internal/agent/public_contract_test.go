package agent

import (
	"context"
	"encoding/json/v2"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestBackendNamesCanonicalizeAllParts(t *testing.T) {
	for _, c := range []struct {
		alias string
		want  Source
	}{
		{"spore-regular", SourceRegular}, {"spore-native", SourceRegular},
		{"spore-slim", SourceSlim}, {"pi-rewrite", SourceSlim}, {"pi-native", SourceSlim},
	} {
		source, err := ParseSource(c.alias)
		if err != nil || source != c.want {
			t.Fatal(c.alias, source, err)
		}
		input := map[string]string{"preset": c.alias}
		for _, part := range Parts {
			input[part] = c.alias
		}
		data, err := json.Marshal(input)
		if err != nil {
			t.Fatal(err)
		}
		var composition Composition
		if err := protocol.Decode(data, &composition); err != nil {
			t.Fatal(c.alias, err)
		}
		data, err = json.Marshal(composition)
		if err != nil {
			t.Fatal(err)
		}
		var saved map[string]any
		if err := json.Unmarshal(data, &saved); err != nil {
			t.Fatal(err)
		}
		var resolved map[string]any
		if err := json.Unmarshal(composition.Resolved("fixture"), &resolved); err != nil {
			t.Fatal(err)
		}
		for _, part := range append([]string{"preset"}, Parts...) {
			if saved[part] != string(c.want) || resolved[part] != string(c.want) {
				t.Error(c.alias, part, saved[part], resolved[part])
			}
			if part != "preset" && composition.Source(part) != c.want {
				t.Error(c.alias, part, composition.Source(part))
			}
		}
	}
	data, err := json.Marshal(Composition{})
	var defaults map[string]any
	if err != nil || json.Unmarshal(data, &defaults) != nil || defaults["preset"] != string(SourceRegular) {
		t.Fatal("default composition is not regular", err)
	}
	for _, invalid := range []string{"", "pi", "Pi-rewrite", "Spore-slim", "spore-slim ", "spore-regular "} {
		if _, err := ParseSource(invalid); err == nil {
			t.Error("invalid source parsed", invalid)
		}
		data, err := json.Marshal(invalid)
		if err != nil {
			t.Fatal(err)
		}
		var source Source
		if err := json.Unmarshal(data, &source); err == nil {
			t.Error("invalid source decoded", invalid)
		}
	}
}

type interchangeableBackend struct{}

func (interchangeableBackend) Name() string { return "fake" }
func (interchangeableBackend) Create(context.Context, sandbox.Profile) (sandbox.Environment, error) {
	return &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "fixture"}}}, nil
}

func TestBackendCanBeReplacedThroughInterfaces(t *testing.T) {
	var backend sandbox.Backend = interchangeableBackend{}
	environment, err := backend.Create(t.Context(), sandbox.Profile{})
	if err != nil {
		t.Fatal(err)
	}
	output, err := environment.Execute(t.Context(), sandbox.Operation{Kind: sandbox.OpRead, Path: "fixture"})
	if err != nil || output.Stdout != "fixture" || backend.Name() != "fake" || environment.Isolation().Backend != "fake" {
		t.Fatal(output, err)
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

type contractFeature struct{}

func (contractFeature) Name() string                   { return "fixture" }
func (contractFeature) ContractVersion() uint32        { return 1 }
func (contractFeature) Capabilities() []string         { return nil }
func (contractFeature) Tools() []Tool                  { return nil }
func (contractFeature) Activate(context.Context) error { return nil }
func (contractFeature) Shutdown(context.Context) error { return nil }

func TestPublicContractsUseInterfacesAndSafeDefaults(t *testing.T) {
	var provider models.Provider = models.NewScripted(nil)
	var tool Tool = &testTool{name: "read"}
	var feature FeatureModule = contractFeature{}
	var backend sandbox.Backend = interchangeableBackend{}
	var environment sandbox.Environment = &sandbox.FakeEnvironment{}
	if provider.Model().ContextTokens <= provider.Model().OutputTokens || tool.Definition().Name != "read" ||
		feature.Name() != "fixture" || backend.Name() != "fake" || environment.Isolation().Backend != "fake" {
		t.Fatal("public interfaces differ")
	}
	message := models.UserMessage("inspect the project")
	if message.Role != "user" || message.Text != "inspect the project" || (sandbox.Profile{}).Network {
		t.Fatal("unsafe defaults", message)
	}
}

func TestCancellationBeforeProviderHasOneTerminal(t *testing.T) {
	h := newHarness(t, nil)
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := h.run(ctx); err == nil || len(h.provider.Requests()) != 0 || finished(t, h.events).Status != "cancelled" {
		t.Fatal("cancelled request reached provider or had the wrong terminal", err)
	}
}
