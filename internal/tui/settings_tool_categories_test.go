package tui

import (
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestSettingsToolCategoryChoiceOrder(t *testing.T) {
	input := []string{"web_search", "service", "computer_use", "search", "bash", "jobs", "edit", "discover_resources", "write", "read"}
	entry := &protocol.Setting{Key: "tools", Choices: jsonArray(jsonOf(input))}
	before := jsonOf(entry.Choices)
	menu := openChecks(entry, jsonOf([]string{"read", "service"}))
	want := []string{"read", "write", "edit", "bash", "search", "jobs", "service", "discover_resources", "web_search", "computer_use"}
	var names []string
	for index := range menu.choices {
		names = append(names, menu.name(index))
		if menu.has(menu.name(index)) != slices.Contains([]string{"read", "service"}, menu.name(index)) {
			t.Fatalf("opening the menu changed selection: %s", menu.name(index))
		}
	}
	if !slices.Equal(names, want) {
		t.Fatalf("order = %v, want %v", names, want)
	}
	if !sameValue(jsonOf(entry.Choices), before) {
		t.Fatal("display ordering mutated server choices")
	}
	for name, heading := range map[string]string{
		"read": "Core Tools", "search": "Expanded Core Tools", "discover_resources": "Extra Tools (Disabled)",
	} {
		if got := menu.sectionStart(menu.index(name)); got != heading {
			t.Fatalf("%s heading = %q, want %q", name, got, heading)
		}
	}
	for _, name := range []string{"write", "jobs", "web_search"} {
		if heading := menu.sectionStart(menu.index(name)); heading != "" {
			t.Fatalf("duplicate heading at %s: %q", name, heading)
		}
	}
	menu.filter = "web"
	if heading := menu.sectionStart(menu.index("web_search")); heading != "Extra Tools (Disabled)" {
		t.Fatal("filtered extra heading:", heading)
	}
	menu.toggle(menu.index("discover_resources"))
	if heading := menu.sectionStart(menu.index("web_search")); heading != "Extra Tools (Enabled)" {
		t.Fatal("filtered enabled heading:", heading)
	}
}

func TestSettingsToolCatalogCategories(t *testing.T) {
	for _, test := range []struct {
		name    string
		value   any
		enabled bool
	}{
		{"missing", nil, false},
		{"empty", []string{}, false},
		{"minimal", protocol.MinimalToolChoices, false},
		{"discovery", []string{"discover_resources"}, true},
	} {
		t.Run(test.name, func(t *testing.T) {
			a, _ := openSettingsApp(t, "/settings",
				settingRow("tools", "list", test.value, "choices", protocol.ToolChoices))
			a.settings.openGroup(tabCapabilities)
			screen := a.text()
			for _, heading := range []string{"Core Tools", "Expanded Core Tools", extraToolsHeading(test.enabled)} {
				if !strings.Contains(screen, heading) {
					t.Fatalf("missing %q:\n%s", heading, screen)
				}
			}
			var names []string
			for _, row := range a.settings.catalogRows() {
				if row.tool == "" {
					continue
				}
				names = append(names, row.tool)
				wantGroup := "Extra Tools"
				switch row.tool {
				case "read", "write", "edit", "bash":
					wantGroup = "Core Tools"
				case "search", "jobs", "service":
					wantGroup = "Expanded Core Tools"
				}
				if got := row.group(); got != wantGroup {
					t.Fatalf("%s group = %q, want %q", row.tool, got, wantGroup)
				}
			}
			want := []string{"read", "write", "edit", "bash", "search", "jobs", "service", "discover_resources"}
			want = append(want, protocol.OptionalToolChoices[1:]...)
			if !slices.Equal(names, want) {
				t.Fatalf("catalog order = %v, want %v", names, want)
			}
			if len(a.settings.drafts) != 0 {
				t.Fatal("rendering changed saved selections", a.settings.drafts)
			}
		})
	}
}

func TestSettingsExtraToolsDiscoveryToggle(t *testing.T) {
	a, _ := openSettingsApp(t, "/settings",
		settingRow("tools", "list", protocol.MinimalToolChoices, "choices", protocol.ToolChoices))
	w := a.settings
	w.openGroup(tabCapabilities)
	entry := w.entry("tools")
	menu := openChecks(entry, w.effective(entry))
	for _, name := range protocol.MinimalToolChoices {
		if !menu.rowEnabled(menu.index(name)) {
			t.Fatalf("core tool %s depends on discovery", name)
		}
	}
	if !menu.rowEnabled(menu.index("discover_resources")) || menu.rowEnabled(menu.index("browser_use")) {
		t.Fatal("discovery must be selectable while other extras are disabled")
	}
	// Keep the existing shortcut: activating an extra also enables discovery.
	w.catalogEnter(catalogRow{entry, "browser_use"})
	menu = openChecks(entry, w.effective(entry))
	if !menu.has("discover_resources") || !menu.has("browser_use") || !menu.rowEnabled(menu.index("computer_use")) {
		t.Fatal("activating an extra did not enable discovery")
	}
	if !strings.Contains(a.text(), "Extra Tools (Enabled)") {
		t.Fatal(a.text())
	}
	w.catalogEnter(catalogRow{entry, "discover_resources"})
	menu = openChecks(entry, w.effective(entry))
	if menu.has("discover_resources") || menu.has("browser_use") {
		t.Fatal("disabling discovery retained extra tools")
	}
	for _, name := range protocol.MinimalToolChoices {
		if !menu.has(name) {
			t.Fatalf("disabling discovery cleared core tool %s", name)
		}
	}
	if !strings.Contains(a.text(), "Extra Tools (Disabled)") {
		t.Fatal(a.text())
	}
	if got := toolProfile(w.effective(entry)); got != "Minimal" {
		t.Fatal("display categories changed preset membership:", got)
	}
}
