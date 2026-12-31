package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/tools"
)

func TestSharedOutputDefaultsAndSavedOverrides(t *testing.T) {
	for _, preset := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, override := range []*agent.Source{nil, &preset} {
			composition := agent.Composition{Preset: preset, Tools: &preset, ToolOutput: override}
			raw, err := json.Marshal(composition)
			must(t, err)
			var saved agent.Composition
			must(t, json.Unmarshal(raw, &saved))
			want := agent.SourceRegular
			if override != nil {
				want = *override
			}
			for _, current := range []agent.Composition{composition, saved} {
				if current.Source("tool_output") != want || current.Source("agent_loop") != preset || current.Source("context") != preset || current.Source("tool_schemas") != preset {
					t.Fatal("composition changed unrelated parts", current)
				}
				config := promptFixture(t)
				config.AgentBackend = current
				entries := SettingsInventory(&config)
				found := false
				for _, entry := range entries.Entries {
					if entry.Key == "agent_components.tool_output" {
						found = true
						if string(entry.Value) != `"`+string(want)+`"` {
							t.Fatal(entry)
						}
					}
				}
				if !found {
					t.Fatal("output source missing from settings")
				}
			}
		}
	}
}

func TestSharedOutputSessionResume(t *testing.T) {
	for _, override := range []bool{false, true} {
		app := liveApp(t, func(c *Config) {
			c.AgentBackend.Preset = agent.SourceSlim
			if override {
				legacy := agent.SourceSlim
				c.AgentBackend.ToolOutput = &legacy
			}
		})
		id := app.SessionID()
		config := app.Config()
		must(t, app.Close())
		resumed, err := OpenApplication(config, "", &id)
		must(t, err)
		current := resumed.Config()
		want := agent.SourceRegular
		if override {
			want = agent.SourceSlim
		}
		if current.AgentBackend.Source("tool_output") != want || current.AgentBackend.Source("context") != agent.SourceSlim {
			t.Fatal(current.AgentBackend)
		}
		must(t, resumed.Close())
	}
}

func TestDeferredCoreNormalizationPreservesSharedCalls(t *testing.T) {
	for _, preset := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		core, err := tools.Compose(agent.Composition{Preset: preset}, agent.PiAssets("/workspace", []string{"read", "write", "edit", "bash"}))
		must(t, err)
		configured, err := ConfigureToolDiscovery(core, []string{"read"}, nil)
		must(t, err)
		deferred := configured[0].(*deferredTool)
		if _, err := deferred.NormalizeArguments(jsontext.Value(`{"file":"fixture"}`)); err == nil {
			t.Fatal("normalization loaded a tool")
		}
		_, err = configured[len(configured)-1].Execute(t.Context(), jsontext.Value(`{"type":"Tool","load":"read"}`), nil)
		must(t, err)
		result, err := deferred.NormalizeArguments(jsontext.Value(`{"file":"fixture","lines":1}`))
		must(t, err)
		if !strings.Contains(string(result), `"path":"fixture"`) || strings.Contains(string(result), `"file"`) || !strings.Contains(string(result), `"limit":1`) {
			t.Fatal(string(result))
		}
		if _, err := deferred.NormalizeArguments(jsontext.Value(`{"path":"fixture","file":"fixture"}`)); err == nil {
			t.Fatal("alias conflict passed")
		}
		deferred.ResetSession()
		if _, err := deferred.NormalizeArguments(jsontext.Value(`{"file":"fixture"}`)); err == nil {
			t.Fatal("reset tool stayed loaded")
		}
	}
}
