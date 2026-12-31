package harness

import (
	"slices"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func TestDelegateToolFollowsSubagentSetting(t *testing.T) {
	for _, test := range []struct {
		config            string
		enabled, deferred bool
	}{
		{`{"tools":["read"]}`, false, false},
		{`{"tools":["read","delegate"]}`, false, false},
		{`{"tools":["read","delegate"],"delegation_enabled":false}`, false, false},
		{`{"tools":["read","delegate"],"deferred_tools":["delegate"],"delegation_enabled":false}`, false, false},
		{`{"tools":["read"],"delegation_enabled":true}`, true, true},
		{`{"tools":["read","delegate"],"delegation_enabled":true}`, true, true},
		{`{"tools":["read","delegate"],"delegation_enabled":true,"defer_optional_tools":false}`, true, false},
		{`{"tools":["read"],"delegation_enabled":true,"defer_optional_tools":false,"deferred_tools":["delegate"]}`, true, true},
	} {
		t.Run(test.config, func(t *testing.T) {
			config := mustLoad(t, test.config)
			must(t, config.Validate())
			wantTools := []string{"read"}
			registered := []agent.Tool{discoveryToolFixture("read")}
			if test.enabled {
				wantTools = append(wantTools, "delegate")
				registered = append(registered, discoveryToolFixture("delegate"))
			}
			var wantDeferred []string
			if test.deferred {
				wantTools = append(wantTools, "discover_resources")
				wantDeferred = []string{"delegate"}
			}
			if got := config.EffectiveTools(); !slices.Equal(got, wantTools) {
				t.Fatalf("tools = %v, want %v", got, wantTools)
			}
			if got := config.EffectiveDeferredTools(); !slices.Equal(got, wantDeferred) {
				t.Fatalf("deferred tools = %v, want %v", got, wantDeferred)
			}
			if _, err := ConfigureToolDiscovery(registered, config.EffectiveDeferredTools(), nil); err != nil {
				t.Fatal("derived tool selection cannot build a catalog", err)
			}
		})
	}
}

func TestSettingsCanDisableDelegationWithLegacyToolEntry(t *testing.T) {
	for _, value := range []any{false, nil} {
		config := mustLoad(t, `{"tools":["read","delegate"],"delegation_enabled":true}`)
		updated, err := updatedSettingsConfig(&config, settingsUpdate(t, 0, map[string]any{"delegation_enabled": value}))
		must(t, err)
		if updated.DelegationEnabled || slices.Contains(updated.EffectiveTools(), "delegate") || slices.Contains(updated.EffectiveDeferredTools(), "delegate") {
			t.Fatalf("delegation remains enabled after saving %v", value)
		}
		if !slices.Contains(updated.Tools, "delegate") {
			t.Fatal("rewrote the legacy tool list")
		}
	}
	config := mustLoad(t, `{"tools":["read"],"delegation_enabled":false}`)
	updated, err := updatedSettingsConfig(&config, settingsUpdate(t, 0, map[string]any{"delegation_enabled": true}))
	must(t, err)
	if !slices.Contains(updated.EffectiveTools(), "delegate") || !slices.Contains(updated.EffectiveDeferredTools(), "delegate") {
		t.Fatal("the sub-agent setting did not enable delegate")
	}
	if !slices.Equal(updated.Tools, []string{"read"}) {
		t.Fatal("enabling sub-agents rewrote the explicit tool list")
	}
}
