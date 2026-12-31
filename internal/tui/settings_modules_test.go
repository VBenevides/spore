package tui

import (
	"slices"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func TestSettingsHidesModulesAndKeepsSavedValue(t *testing.T) {
	for _, value := range []any{nil, []string{}, []string{"fixture"}} {
		a, sender := openSettingsApp(t, "/settings",
			settingRow("modules", "list", value, "choices", []string{"fixture"}),
			settingRow("web_network", "boolean", false))
		a.settings.openGroup(tabCapabilities)
		isModules := func(entry *protocol.Setting) bool { return entry.Key == "modules" }

		if slices.ContainsFunc(a.settings.entries(), isModules) {
			t.Fatal("modules is listed", value)
		}
		a.typeText("/modules")
		if slices.ContainsFunc(a.settings.entries(), isModules) {
			t.Fatal("search finds modules", value)
		}
		a.press(tcell.KeyEsc, 0)

		a.settings.openGroup(tabCapabilities)
		a.press(tcell.KeyEnter, 0)
		update := appliedUpdate(t, sender)
		if _, changed := update.Changes["modules"]; changed || len(update.Changes) != 1 {
			t.Fatal("saving another setting changed modules", update.Changes)
		}
	}
}
