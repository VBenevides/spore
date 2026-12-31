package tui

import (
	"encoding/json/v2"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func settingRow(key, kind string, value any, extra ...any) map[string]any {
	row := map[string]any{"key": key, "kind": kind, "value": value, "default": value, "saved": nil,
		"description": "About " + key, "source": "default", "scope": "user", "application": "restart", "group": protocol.Group(key)}
	for index := 0; index+1 < len(extra); index += 2 {
		row[extra[index].(string)] = extra[index+1]
	}
	return row
}

func settingsResult(t *testing.T, revision int, rows ...map[string]any) string {
	t.Helper()
	raw, err := json.Marshal(map[string]any{"revision": revision, "entries": rows})
	if err != nil {
		t.Fatal(err)
	}
	return `"result":` + string(raw)
}

func openSettingsApp(t *testing.T, command string, rows ...map[string]any) (*app, *recordingSender) {
	t.Helper()
	a, sender := readyApp(t)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(110, 44)
	a.enter(command)
	a.respond(t, sender, settingsResult(t, 7, rows...))
	a.text()
	if a.settings == nil || a.settings.snapshot == nil {
		t.Fatal(a.text())
	}
	return a, sender
}

func appliedUpdate(t *testing.T, sender *recordingSender) protocol.SettingsUpdate {
	t.Helper()
	command, ok := sender.last().(protocol.ApplySettingsCommand)
	if !ok {
		t.Fatal(sender.commands)
	}
	return command.Update
}

func TestSettingsTogglesBooleanWithRevision(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("auto_resume", "boolean", false))
	if screen := a.text(); !strings.Contains(screen, "▸Startup") || !strings.Contains(screen, "About auto_resume") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	update := appliedUpdate(t, sender)
	if update.Revision != 7 || string(update.Changes["auto_resume"]) != "true" {
		t.Fatal(update)
	}
	a.respond(t, sender, settingsResult(t, 8, settingRow("auto_resume", "boolean", true)))
	if screen := a.text(); !strings.Contains(screen, "Saved. Startup defaults") || strings.Contains(screen, "unsaved") {
		t.Fatal(screen)
	}
}

func TestSettingsRetriesStaleRevisionOnce(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("auto_resume", "boolean", false))
	a.press(tcell.KeyEnter, 0)
	stale := `"error":{"message":"reload before applying"}`
	a.respond(t, sender, stale)
	if sender.last() != (protocol.GetSettingsCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, settingsResult(t, 9, settingRow("auto_resume", "boolean", false)))
	if update := appliedUpdate(t, sender); update.Revision != 9 || string(update.Changes["auto_resume"]) != "true" {
		t.Fatal(update)
	}
	count := len(sender.commands)
	a.respond(t, sender, stale)
	if len(sender.commands) != count || !strings.Contains(a.settings.message, "Reload before applying.") {
		t.Fatal(sender.commands, a.settings.message)
	}
}

func TestSettingsAsksBeforeLoweringProtection(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("approval_policy", "enum", "lax",
		"choices", []string{"off", "lax", "strict"}, "confirmation", "Approval is off."))
	a.settings.openGroup(tabCapabilities)
	a.text()
	a.press(tcell.KeyEnter, 0)
	a.press(tcell.KeyUp, 0)
	a.press(tcell.KeyEnter, 0)
	count := len(sender.commands)
	// The risk and both answers stand out in a popup.
	if screen := a.text(); !strings.Contains(screen, "Warning: less protection") || !strings.Contains(screen, "Approval is off.") || !strings.Contains(screen, "y Yes, save it") {
		t.Fatal(screen)
	}
	a.typeText("n")
	if len(sender.commands) != count || !strings.Contains(a.settings.message, "Cancelled") {
		t.Fatal(sender.commands)
	}
	open := func() {
		a.press(tcell.KeyEnter, 0)
		a.press(tcell.KeyUp, 0)
		a.press(tcell.KeyEnter, 0)
		a.text()
	}
	// Enter starts at No.
	open()
	a.press(tcell.KeyEnter, 0)
	if len(sender.commands) != count || a.settings.confirmKey != "" {
		t.Fatal(sender.commands)
	}
	// The window answers again after a cancel.
	open()
	a.press(tcell.KeyEsc, 0)
	open()
	// Caps Lock sends an upper-case answer.
	a.typeText("Y")
	if update := appliedUpdate(t, sender); string(update.Changes["approval_policy"]) != `"off"` {
		t.Fatal(update)
	}
}

func TestSettingsRiskPopupTakesArrowsAndClicks(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("approval_policy", "enum", "lax",
		"choices", []string{"off", "lax", "strict"}, "confirmation", "Approval is off."))
	a.settings.openGroup(tabCapabilities)
	open := func() {
		a.text()
		a.press(tcell.KeyEnter, 0)
		a.press(tcell.KeyUp, 0)
		a.press(tcell.KeyEnter, 0)
		a.text()
	}
	open()
	count := len(sender.commands)
	// A click outside the answers keeps the popup.
	a.settings.click(0, 0)
	no := a.settings.choiceHits[0].rect
	a.runSettings(a.settings.click(no.X, no.Y))
	if len(sender.commands) != count || a.settings.confirmKey != "" {
		t.Fatal(sender.commands)
	}
	open()
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyEnter, 0)
	if update := appliedUpdate(t, sender); string(update.Changes["approval_policy"]) != `"off"` {
		t.Fatal(update)
	}
}

func TestSettingsEditsTextAndQuota(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings",
		settingRow("quota", "object", map[string]any{"max_processes": 4}))
	a.typeText("/Max concurrent")
	a.press(tcell.KeyEnter, 0)
	a.press(tcell.KeyEnter, 0)
	if a.settings.editor == nil || a.settings.editor.Text() != "4" {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyBackspace2, 0)
	a.typeText("x9")
	a.press(tcell.KeyEnter, 0)
	if update := appliedUpdate(t, sender); string(update.Changes["quota"]) != `{"max_processes":9}` || len(update.Changes) != 1 {
		t.Fatal(update)
	}
}

func TestSettingsSearchFindsAndJumps(t *testing.T) {
	a, _ := openSettingsApp(t, "/settings",
		settingRow("auto_resume", "boolean", false), settingRow("sandbox_scan_limit", "number", 5))
	a.typeText("/scan")
	if screen := a.text(); !strings.Contains(screen, "Sandbox · Tool limits") || strings.Contains(screen, "Auto resume") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	if a.settings.searching || a.settings.group != tabSandbox {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEsc, 0)
	if a.settings != nil {
		t.Fatal("window stayed open")
	}
}

func TestSettingsLegacyCheckDependenciesRemainSupported(t *testing.T) {
	// Legacy server metadata can still contain the hidden checks tool.
	choices := append(slices.Clone(protocol.ToolChoices), "checks")
	menu := openChecks(&protocol.Setting{Key: "tools", Choices: jsonArray(jsonOf(choices))}, jsonOf([]string{}))
	menu.toggle(menu.index("checks"))
	for _, name := range []string{"discover_resources", "checks", "jobs", "bash"} {
		if !menu.has(name) {
			t.Fatal(name, menu.note)
		}
	}
	menu.toggle(menu.index("bash"))
	if menu.has("jobs") || menu.has("checks") {
		t.Fatal(menu.note)
	}
	menu.toggle(menu.index("discover_resources"))
	if slices.ContainsFunc(protocol.OptionalToolChoices, menu.has) {
		t.Fatal(menu.values())
	}
	menu.cycleProfile()
	if menu.profile() != "Default" {
		t.Fatal(menu.profile())
	}
}

func TestSettingsToolMenusOmitHiddenAndDerivedTools(t *testing.T) {
	legacy := []string{"read", "bash", "jobs", "discover_resources", "todo", "delegate", "checks", "discover_tools", "resources"}
	a, _ := openSettingsApp(t, "/settings",
		settingRow("tools", "list", legacy, "choices", protocol.ToolChoices))
	a.settings.openGroup(tabCapabilities)
	var visible []string
	for _, row := range a.settings.catalogRows() {
		visible = append(visible, row.tool)
		if slices.Contains([]string{"todo", "delegate", "checks", "discover_tools", "resources"}, row.tool) {
			t.Fatalf("hidden tool appears in the catalog: %s", row.tool)
		}
	}
	menu := openChecks(a.settings.entry("tools"), jsonOf(legacy))
	for _, name := range []string{"todo", "delegate", "checks", "discover_tools", "resources"} {
		if menu.index(name) >= 0 {
			t.Fatalf("hidden tool appears in the checkbox menu: %s", name)
		}
	}
	if !slices.Contains(visible, "browser_use") || !slices.Contains(visible, "discover_resources") {
		t.Fatal("removed unrelated tools", visible)
	}
}

func TestSettingsCatalogTogglesTool(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings",
		settingRow("tools", "list", protocol.MinimalToolChoices, "choices", protocol.ToolChoices))
	a.settings.openGroup(tabCapabilities)
	if screen := a.text(); !strings.Contains(screen, "Core Tools") || !strings.Contains(screen, "Expanded Core Tools") || !strings.Contains(screen, "Extra Tools (Disabled)") || !strings.Contains(screen, "Minimal") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyDown, 0)
	a.typeText(" ")
	if !strings.Contains(a.text(), "Source: default") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEnter, 0)
	name := a.settings.catalogRows()[1].tool
	if update := appliedUpdate(t, sender); name == "" || strings.Contains(string(update.Changes["tools"]), `"`+name+`"`) {
		t.Fatal(name, update)
	}
}

func TestSettingsModelRowStoresDraftRoute(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("pinned_model", "text", ""))
	a.settings.openGroup(tabAuth)
	a.press(tcell.KeyEnter, 0)
	if _, ok := sender.last().(protocol.ListModelsCommand); !ok {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"models":[{"provider":"codex","id":"gpt"}]}`)
	count := len(sender.commands)
	a.press(tcell.KeyEnter, 0)
	if len(sender.commands) != count || a.picker != nil || string(a.settings.drafts["pinned_model"]) != `"codex/gpt"` {
		t.Fatal(sender.commands, a.settings.drafts)
	}
	a.press(tcell.KeyEsc, 0)
	if !strings.Contains(a.text(), "Unsaved edits") {
		t.Fatal(a.text())
	}
	a.typeText("d")
	if a.settings != nil {
		t.Fatal("window stayed open")
	}
}

func TestSettingsCommandsChooseTheTab(t *testing.T) {
	rows := []map[string]any{settingRow("auto_resume", "boolean", false), settingRow("api_proxy.enabled", "boolean", false)}
	a, sender := openSettingsApp(t, "/api-proxy configure", rows...)
	if a.settings.group != tabAPIProxy {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEnter, 0)
	if command, ok := sender.last().(protocol.APIProxyCommand); !ok || command.Action.Action != "enable" {
		t.Fatal(sender.commands)
	}
}

const permissionsResult = `"result":{"permissions":{"revision":3,"deny_read":["~/.ssh"],"bash_allow":[],"backend":"docker","file":"/tmp/permissions.toml",` +
	`"conflicts":[{"kind":"blocking","shadowed_list":"deny_read","shadowed_index":0,"message":"shadowed rule"}]}}`

func TestPermissionsMenuConfirmsWideningChanges(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("permissions.deny_read", "read-only", []string{}))
	a.settings.openGroup(tabSandbox)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.PermissionListCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, permissionsResult)
	if screen := a.text(); !strings.Contains(screen, "~/.ssh — shadowed rule") || !strings.Contains(screen, "[Blocked]") {
		t.Fatal(screen)
	}
	count := len(sender.commands)
	a.typeText("d")
	a.press(tcell.KeyEnter, 0)
	if len(sender.commands) != count || !strings.Contains(a.text(), "widens access") {
		t.Fatal(sender.commands, a.text())
	}
	a.press(tcell.KeyEnter, 0)
	command, ok := sender.last().(protocol.PermissionEditCommand)
	if !ok || command.Action != "delete" || command.List != "deny_read" || *command.Index != 0 || command.Value != nil || *command.Revision != 3 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"permissions":{"deny_read":[],"restart_pending":true}}`)
	if !strings.Contains(a.permissions.message, "restart automatically") {
		t.Fatal(a.permissions.message)
	}
	a.press(tcell.KeyEsc, 0)
	if a.permissions != nil || a.settings == nil {
		t.Fatal("menu did not return to settings")
	}
}

func TestPermissionsInputRefusesEmptyAndDuplicateRows(t *testing.T) {
	menu := &permissionsMenu{}
	menu.load([]byte(`{"deny_read":["a"]}`))
	menu.key(Key{Code: KeyChar, Rune: 'a'})
	if command, _ := menu.key(Key{Code: KeyEnter}); command != nil || !strings.Contains(menu.prompt.problem, "empty") {
		t.Fatal(menu.prompt)
	}
	menu.paste("a")
	if command, _ := menu.key(Key{Code: KeyEnter}); command != nil || !strings.Contains(menu.prompt.problem, "duplicate") {
		t.Fatal(menu.prompt)
	}
	menu.paste("b")
	command, _ := menu.key(Key{Code: KeyEnter})
	if command == nil || command.Action != "add" || *command.Value != "ab" || command.Index != nil {
		t.Fatal(command)
	}
}

func TestSettingsSmallScreenWrapsWarning(t *testing.T) {
	a, _ := openSettingsApp(t, "/settings", settingRow("pinned_model", "text", ""))
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(24, 8)
	if screen := a.text(); !strings.Contains(screen, "small") {
		t.Fatal(screen)
	}
}
