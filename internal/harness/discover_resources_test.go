package harness

import (
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestDiscoverResourcesSeparatesSchemasAndContent(t *testing.T) {
	f := newSkillFixture(t)
	f.workspaceSkill("skills/shared/SKILL.md", "shared")
	f.globalSkill("manual", "---\nname: manual\ndescription: Manual\ndisable-model-invocation: true\n---\nMANUAL BODY", 0o600)
	f.entry("template", ResourcePrompt, "template.md")
	f.write(filepath.Join(f.config.Workspace, "template.md"), "Hello {{name}}", 0o600)
	f.trust("template.md", "Hello {{name}}")
	fixture := discoveryToolFixture("shared")
	configured, err := ConfigureToolDiscovery([]agent.Tool{fixture}, []string{"shared"}, NewResources(f.config))
	must(t, err)
	discovery := configured[1]
	if discovery.Definition().Name != "discover_resources" {
		t.Fatal(discovery.Definition().Name)
	}
	resourceList, err := discovery.Execute(t.Context(), []byte(`{"type":"Resource","query":"SHARED","load":null}`), nil)
	must(t, err)
	if !strings.Contains(resourceList, `"kind":"skill"`) || strings.Contains(resourceList, "body.") || configured[0].(agent.Hidden).Exposed() {
		t.Fatal("resource query loaded content or a schema", resourceList)
	}
	resource, err := discovery.Execute(t.Context(), []byte(`{"type":"Resource","query":null,"load":"shared"}`), nil)
	must(t, err)
	if !strings.Contains(resource, "shared body.") || !strings.Contains(resource, `"invocation":"model"`) || configured[0].(agent.Hidden).Exposed() {
		t.Fatal(resource)
	}
	for _, request := range []string{
		`{"type":"Resource","load":"manual"}`,
		`{"type":"Tool","load":"template"}`,
		`{"type":"Resource","load":"missing"}`,
	} {
		if _, err := discovery.Execute(t.Context(), []byte(request), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal("crossed a catalog or invocation boundary", request, err)
		}
	}
	resourceList, err = discovery.Execute(t.Context(), []byte(`{"type":"Resource","query":""}`), nil)
	must(t, err)
	if strings.Contains(resourceList, "manual") || strings.Contains(resourceList, f.config.Workspace) {
		t.Fatal(resourceList)
	}
	template, err := discovery.Execute(t.Context(), []byte(`{"type":"Resource","load":"template"}`), nil)
	must(t, err)
	if !strings.Contains(template, "Hello {{name}}") {
		t.Fatal("template text was not preserved", template)
	}
	f.write(filepath.Join(f.config.Workspace, "template.md"), "CHANGED", 0o600)
	if _, err := discovery.Execute(t.Context(), []byte(`{"type":"Resource","load":"template"}`), nil); err == nil {
		t.Fatal("changed template bypassed file trust")
	}
	_, err = discovery.Execute(t.Context(), []byte(`{"type":"Tool","load":"shared","query":null}`), nil)
	must(t, err)
	if !configured[0].(agent.Hidden).Exposed() || fixture.calls.Load() != 0 {
		t.Fatal("schema load executed a tool or failed to expose it")
	}
	prompt, skills := ExpandMentions(&f.config, "/skill:manual")
	if len(skills) != 1 || !strings.Contains(prompt, "MANUAL BODY") {
		t.Fatal("manual invocation stopped working", prompt)
	}
}

func TestDiscoverResourcesArgumentsAndDisabledContent(t *testing.T) {
	configured, err := ConfigureToolDiscovery(nil, nil, nil)
	must(t, err)
	discovery := configured[0]
	for _, args := range []string{
		`{}`, `null`, `[]`, `{"query":""}`, `{"type":null,"query":""}`,
		`{"type":false,"query":""}`, `{"type":"tool","query":""}`,
		`{"type":"Tool"}`, `{"type":"Tool","query":null,"load":null}`,
		`{"type":"Tool","query":false}`, `{"type":"Tool","query":0}`,
		`{"type":"Tool","load":false}`, `{"type":"Tool","load":0}`,
		`{"type":"Tool","load":""}`, `{"type":"Tool","query":"","load":"name"}`,
		`{"type":"Tool","query":"","other":null}`, `{"type":"Tool","type":"Resource","query":""}`,
		`{"type":"Resource","query":""}`, `{"type":"Resource","load":"anything"}`,
		fmt.Sprintf(`{"type":"Tool","query":%q}`, strings.Repeat("x", 129)),
		fmt.Sprintf(`{"type":"Tool","load":%q}`, strings.Repeat("x", 129)),
		fmt.Sprintf(`{"type":"Resource","load":%q}`, strings.Repeat("x", 2049)),
	} {
		if _, err := discovery.Execute(t.Context(), []byte(args), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Errorf("accepted %s: %v", args, err)
		}
	}
	for _, args := range []string{`{"type":"Tool","query":""}`, `{"type":"Tool","query":"","load":null}`} {
		result, err := discovery.Execute(t.Context(), []byte(args), nil)
		if err != nil || !strings.Contains(result, `"results":[]`) {
			t.Fatal(result, err)
		}
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := discovery.Execute(ctx, []byte(`{"type":"Resource","query":""}`), nil); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatal(err)
	}
}

func TestDiscoverResourcesDoesNotScanContentForToolQueries(t *testing.T) {
	config := referenceConfig(t)
	config.Resources = []ResourceEntry{{Name: "invalid", Kind: "invalid"}}
	configured, err := ConfigureToolDiscovery(nil, nil, NewResources(config))
	must(t, err)
	if _, err := configured[0].Execute(t.Context(), []byte(`{"type":"Tool","query":""}`), nil); err != nil {
		t.Fatal("tool query touched the invalid resource catalog", err)
	}
	if _, err := configured[0].Execute(t.Context(), []byte(`{"type":"Resource","query":""}`), nil); err == nil {
		t.Fatal("invalid resource catalog was accepted")
	}
}

func TestDiscoverResourcesReferencesKeepReadBoundaries(t *testing.T) {
	config, path := installedCommitSkill(t)
	configured, err := ConfigureToolDiscovery(nil, nil, NewResources(config))
	must(t, err)
	request := mustJSON(map[string]any{"type": "Resource", "load": commitReference})
	result, err := configured[0].Execute(t.Context(), request, nil)
	must(t, err)
	if !strings.Contains(result, "LOCAL RULES") || strings.Contains(result, config.StateDir) {
		t.Fatal(result)
	}
	skillFile(t, path, "UPDATED RULES")
	result, err = configured[0].Execute(t.Context(), request, nil)
	if err != nil || !strings.Contains(result, "UPDATED RULES") {
		t.Fatal(result, err)
	}
	for _, name := range []string{"format-commit/../outside.md", "format-commit//etc/passwd", "format-commit/SKILL.md"} {
		if _, err := configured[0].Execute(t.Context(), mustJSON(map[string]any{"type": "Resource", "load": name}), nil); err == nil {
			t.Fatal("read an invalid reference", name)
		}
	}
}

func TestDiscoverResourcesBoundsAndSortsResourceQueries(t *testing.T) {
	f := newSkillFixture(t)
	for index := 20; index >= 0; index-- {
		name := fmt.Sprintf("skill-%02d", index)
		f.workspaceSkill("skills/"+name+"/SKILL.md", name)
	}
	configured, err := ConfigureToolDiscovery(nil, nil, NewResources(f.config))
	must(t, err)
	result, err := configured[0].Execute(t.Context(), []byte(`{"type":"Resource","query":""}`), nil)
	must(t, err)
	value, _ := parseTextObject(result)
	entries, _ := objectArray(value, "results")
	if len(entries) != 20 || !strings.Contains(string(entries[0]), `"skill-00"`) || !strings.Contains(string(entries[19]), `"skill-19"`) {
		t.Fatal(result)
	}
}

func TestDiscoverResourcesMigratesWithoutWideningContentAccess(t *testing.T) {
	for _, test := range []struct {
		text    string
		content bool
		tools   []string
	}{
		{`{}`, true, nil},
		{`{"tools":["read","write","edit","bash","jobs","service","discover_tools","web_search","ask_user_question","resources"]}`, true, []string{"read", "search", "write", "edit", "bash", "jobs", "service", "discover_resources", "web_search", "ask_user_question"}},
		{`{"tools":["read","discover_tools"]}`, false, []string{"read", "discover_resources"}},
		{`{"tools":["read","resources"]}`, true, []string{"read", "discover_resources"}},
		{`{"tools":["read","discover_tools","resources"],"deferred_tools":["resources"]}`, true, []string{"read", "discover_resources"}},
		{`{"tools":["read"]}`, false, []string{"read"}},
		{`{"tools":[]}`, false, []string{}},
		{`{"tools":["read","discover_resources"]}`, true, []string{"read", "discover_resources"}},
		{`{"tools":["read","discover_resources"],"resource_loading_enabled":false}`, false, []string{"read", "discover_resources"}},
		{`{"tools":["read","resources"],"resource_loading_enabled":false}`, false, []string{"read", "discover_resources"}},
		{`{"tools":["read","discover_tools"],"resource_loading_enabled":null}`, false, []string{"read", "discover_resources"}},
	} {
		t.Run(test.text, func(t *testing.T) {
			config := mustLoad(t, test.text)
			if config.modelResourcesEnabled() != test.content || test.tools != nil && !slices.Equal(config.Tools, test.tools) {
				t.Fatal(config.Tools, config.ResourceLoading)
			}
			for _, name := range config.EffectiveDeferredTools() {
				if name == "resources" || name == "discover_tools" || name == "discover_resources" {
					t.Fatal("discovery was deferred", name)
				}
			}
			updated, err := updatedSettingsConfig(&config, settingsUpdate(t, 0, map[string]any{"tools": config.Tools}))
			must(t, err)
			roundTrip := mustLoad(t, string(mustJSON(updated)))
			if roundTrip.modelResourcesEnabled() != test.content {
				t.Fatal("settings or save changed content access", test.text)
			}
		})
	}
	for _, text := range []string{
		`{"tools":["discover_tools","discover_tools"]}`,
		`{"tools":["read","read","resources"]}`,
		`{"deferred_tools":["discover_resources"]}`,
		`{"resource_loading_enabled":0}`,
		`{"resource_loading_enabled":"false"}`,
	} {
		if _, err := loadText(t, text); err == nil {
			t.Fatal("accepted invalid configuration", text)
		}
	}
}

func TestDiscoverResourcesRegistrationAndSlimBoundary(t *testing.T) {
	for _, test := range []struct {
		name        string
		slim, eager bool
	}{
		{"regular", false, false}, {"regular-eager", false, true}, {"slim", true, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			app := liveApp(t, func(config *Config) {
				config.Tools = []string{"read", "discover_resources"}
				config.DeferOptionalTools = !test.eager
				if test.slim {
					config.AgentBackend.Preset = agent.SourceSlim
				}
			})
			found := false
			for _, tool := range app.Tools() {
				switch tool.Definition().Name {
				case "discover_tools", "resources":
					t.Fatal("legacy tool was registered")
				case "discover_resources":
					found = true
					if hidden, ok := tool.(agent.Hidden); ok && !hidden.Exposed() {
						t.Fatal("discovery is deferred")
					}
				}
			}
			if found == test.slim {
				t.Fatal("wrong discovery availability", found)
			}
		})
	}
}
