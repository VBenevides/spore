package tui

import (
	"encoding/json/jsontext"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// catalogRow is one row of the tool and skill catalogs.
type catalogRow struct {
	entry *protocol.Setting
	tool  string
}

func skillName(key string) string {
	rest, ok := strings.CutPrefix(key, "skills.")
	name, enabled := strings.CutSuffix(rest, ".enabled")
	if !ok || !enabled {
		return ""
	}
	return name
}

func toolGroup(name string) string {
	switch name {
	case "read", "write", "edit", "bash":
		return "Core Tools"
	case "search", "jobs", "service":
		return "Expanded Core Tools"
	default:
		return "Extra Tools"
	}
}

func extraToolsHeading(enabled bool) string {
	if enabled {
		return "Extra Tools (Enabled)"
	}
	return "Extra Tools (Disabled)"
}

func (r catalogRow) group() string {
	switch {
	case r.tool != "":
		return toolGroup(r.tool)
	case skillName(r.entry.Key) != "":
		return r.entry.Source
	}
	return "Configuration"
}

func (r catalogRow) name() string {
	switch {
	case r.tool != "":
		return r.tool
	case skillName(r.entry.Key) != "":
		return skillName(r.entry.Key)
	case r.entry.Key == "tools":
		return "Profile"
	}
	return settingLabel(r.entry.Key)
}

func (r catalogRow) id() string { return firstOf(r.tool, r.entry.Key) }

func (w *settingsWindow) catalogVisible() bool {
	if w.searching || w.group != tabCapabilities {
		return false
	}
	section := w.activeSection()
	return section == "Tools" || section == "Skills"
}

func (w *settingsWindow) catalogRows() []catalogRow {
	var rows []catalogRow
	for _, entry := range w.entries() {
		if strings.HasSuffix(entry.Key, ".agent_visible") || strings.HasSuffix(entry.Key, ".user_visible") || strings.HasSuffix(entry.Key, ".invocation") {
			continue
		}
		rows = append(rows, catalogRow{entry: entry})
		if entry.Key == "tools" {
			for _, choice := range choicesOf(entry) {
				if name := stringValue(choice); name != "" {
					rows = append(rows, catalogRow{entry, name})
				}
			}
		}
	}
	if w.activeSection() == "Skills" {
		fold := func(text string) string { return strings.ToLower(strings.TrimSpace(text)) }
		slices.SortStableFunc(rows, func(x, y catalogRow) int {
			if order := strings.Compare(fold(x.group()), fold(y.group())); order != 0 {
				return order
			}
			if order := strings.Compare(fold(x.name()), fold(y.name())); order != 0 {
				return order
			}
			return strings.Compare(x.entry.Key, y.entry.Key)
		})
	}
	return rows
}

func (w *settingsWindow) skillVisible(entry *protocol.Setting, field string) bool {
	name := skillName(entry.Key)
	if name == "" || w.effective(entry).Kind() != 't' {
		return false
	}
	if other := w.entry("skills." + name + "." + field); other != nil {
		return w.effective(other).Kind() == 't'
	}
	return field == "user_visible"
}

func (w *settingsWindow) toggleSkill(entry *protocol.Setting, field string) settingsEffect {
	name := skillName(entry.Key)
	if name == "" {
		return settingsEffect{}
	}
	key := "skills." + name + "." + field
	restriction := entry.Restriction
	if other := w.entry(key); other != nil && other.Restriction != nil {
		restriction = other.Restriction
	}
	if restriction != nil {
		w.message = *restriction
		return settingsEffect{}
	}
	next := !w.skillVisible(entry, field)
	if next && w.effective(entry).Kind() != 't' {
		other := "agent_visible"
		if field == "agent_visible" {
			other = "user_visible"
		}
		w.drafts["skills."+name+"."+other] = jsonOf(false)
		w.drafts[entry.Key] = jsonOf(true)
	}
	w.drafts[key] = jsonOf(next)
	return w.apply()
}

var skillColumns = []string{"agent_visible", "user_visible"}

func (w *settingsWindow) selectProfile(choice string) settingsEffect {
	tools := map[string][]string{"Default": protocol.DefaultTools, "Minimal": protocol.MinimalToolChoices}[choice]
	if choice == "Custom" {
		w.message = "Custom profile: toggle individual tool checkboxes below."
	}
	entry := w.entry("tools")
	switch {
	case tools == nil || entry == nil:
		return settingsEffect{}
	case entry.Restriction != nil:
		w.message = *entry.Restriction
		return settingsEffect{}
	}
	w.drafts["tools"] = jsonOf(tools)
	return w.apply()
}

// applyChecks saves the tool set after a change made outside the check menu.
func (w *settingsWindow) applyChecks(checks *checkMenu) settingsEffect {
	w.drafts[checks.key] = checks.values()
	if checks.note != "" {
		w.message = checks.note
	}
	return w.apply()
}

func (w *settingsWindow) catalogEnter(row catalogRow) settingsEffect {
	entry := row.entry
	if skillName(entry.Key) != "" {
		return w.toggleSkill(entry, skillColumns[w.column])
	}
	if row.tool == "" && entry.Key != "tools" {
		return w.activate(entry)
	}
	if entry.Restriction != nil {
		w.message = *entry.Restriction
		return settingsEffect{}
	}
	if row.tool == "" {
		current := slices.Index([]string{"Default", "Minimal", "Custom"}, toolProfile(w.effective(entry)))
		w.menu = &choiceMenu{key: "tools.profile", title: "Tool profile", current: current, selected: current,
			choices: []jsontext.Value{jsonOf("Default"), jsonOf("Minimal"), jsonOf("Custom")}}
		return settingsEffect{}
	}
	checks := openChecks(entry, w.effective(entry))
	if checks == nil || checks.index(row.tool) < 0 {
		return settingsEffect{}
	}
	checks.toggle(checks.index(row.tool))
	return w.applyChecks(checks)
}

// catalogKey handles the keys of the catalog. It reports whether it used one.
func (w *settingsWindow) catalogKey(key Key) (settingsEffect, bool) {
	none := settingsEffect{}
	if !w.catalogVisible() || w.sectionFocus || key.Mods != 0 {
		return none, false
	}
	rows := w.catalogRows()
	if w.selected >= len(rows) {
		return none, false
	}
	row := rows[w.selected]
	entry, skill := row.entry, skillName(row.entry.Key) != ""
	switch {
	case key.IsChar(' '):
		w.expanded[row.id()] = !w.expanded[row.id()]
	case key.IsChar('v') && skill:
		return w.toggleSkill(entry, "agent_visible"), true
	case key.IsChar('u') && skill:
		return w.toggleSkill(entry, "user_visible"), true
	case (key.Code == KeyLeft || key.Code == KeyRight) && skill:
		w.column = 0
		if key.Code == KeyRight {
			w.column = 1
		}
	case key.IsChar('p') && entry.Key == "tools":
		if entry.Restriction != nil {
			w.message = *entry.Restriction
			return none, true
		}
		checks := openChecks(entry, w.effective(entry))
		if checks == nil {
			return none, true
		}
		checks.cycleProfile()
		return w.applyChecks(checks), true
	case key.Code == KeyEnter:
		return w.catalogEnter(row), true
	case key.IsChar('r'):
		// A catalog row is not its own setting, so reset the backing one.
		if entry.Restriction == nil {
			w.drafts[entry.Key] = jsontext.Value("null")
			w.message = "Restore default ready. Press a to save it."
		}
	default:
		return none, false
	}
	return none, true
}

func (w *settingsWindow) installed(key string) bool {
	entry := w.entry(key + ".installed")
	return entry != nil && entry.Value.Kind() == 't'
}

func (w *settingsWindow) extensionsVisible() bool { return w.group == tabExtensions && !w.searching }

func (w *settingsWindow) extensionsKey(key Key) (settingsEffect, bool) {
	none := settingsEffect{}
	if !w.extensionsVisible() || key.Mods != 0 {
		return none, false
	}
	switch {
	case key.IsChar('j'):
		w.move(1)
	case key.IsChar('k'):
		w.move(-1)
	case (key.IsChar('i') || key.IsChar('t')) && !w.sectionFocus:
		entry := w.selectedSetting()
		switch {
		case entry == nil:
			w.message = "Loading extension settings..."
		case key.IsChar('t'):
			return w.activate(entry), true
		case w.installed(entry.Key):
			w.message = extensionTitles[slices.Index(extensionKeys, entry.Key)] + " is already installed."
		case entry.Restriction != nil:
			w.message = *entry.Restriction
		default:
			w.saving, w.message = true, "Installing extension..."
			w.install = installStatus{Name: strings.TrimPrefix(entry.Key, "extensions.")}
			return settingsEffect{kind: effectInstall, name: w.install.Name}, true
		}
	// Default and Installed only show state. Only "t" edits Enabled.
	case key.Code == KeyEnter && w.sectionFocus:
		return none, false
	case key.Code == KeyEnter || key.IsChar(' ') || key.IsChar('r'):
	default:
		return none, false
	}
	return none, true
}

func (w *settingsWindow) move(delta int) {
	if w.sectionFocus {
		if count := len(w.sections()); count > 0 {
			w.section = min(max(min(w.section, count-1)+delta, 0), count-1)
			w.selected = 0
		}
		return
	}
	if count := w.fieldCount(); count > 0 {
		w.selected = min(max(min(w.selected, count-1)+delta, 0), count-1)
	}
}

// navigate handles movement between tabs, sections and rows.
func (w *settingsWindow) navigate(key Key) bool {
	page := 5
	if w.sectionFocus {
		page = 3
	}
	switch key.Code {
	case KeyTab, KeyBackTab:
		w.sectionFocus = !w.sectionFocus
	case KeyLeft:
		w.openTabAt((w.group + len(settingsTabs) - 1) % len(settingsTabs))
	case KeyRight:
		w.openTabAt((w.group + 1) % len(settingsTabs))
	case KeyUp:
		w.move(-1)
	case KeyDown:
		w.move(1)
	case KeyHome:
		w.move(-(1 << 20))
	case KeyEnd:
		w.move((1 << 20))
	case KeyPageDown:
		if w.details {
			w.detailScroll += 2
		} else {
			w.move(page)
		}
	case KeyPageUp:
		if w.details {
			w.detailScroll = max(0, w.detailScroll-2)
		} else {
			w.move(-page)
		}
	case KeyEnter:
		if !w.sectionFocus {
			return false
		}
		w.sectionFocus, w.selected = false, 0
	default:
		return false
	}
	return true
}

// openTabAt keeps the focus when the arrows change the tab.
func (w *settingsWindow) openTabAt(group int) { w.group, w.section, w.selected = group, 0, 0 }

// editorKey edits a one-line field. It reports whether the key did something.
func editorKey(e *Editor, key Key, digitsOnly bool, limit int) bool {
	ctrl, alt, shift := key.Ctrl(), key.Alt(), key.Shift || key.Mods&KeyModShift != 0
	if key.Code == KeyChar && !ctrl && !alt {
		if unicode.IsControl(key.Rune) || digitsOnly && (key.Rune < '0' || key.Rune > '9') ||
			limit > 0 && utf8.RuneCountInString(e.Text()) >= limit {
			return false
		}
		e.Insert(key.Rune)
		return true
	}
	if key.Code == KeyChar {
		switch {
		case ctrl && !alt && key.Rune == 'a':
			e.Home(false)
		case ctrl && !alt && key.Rune == 'e':
			e.End(false)
		case ctrl && !alt && key.Rune == 'b':
			e.Left(false)
		case ctrl && !alt && key.Rune == 'f':
			e.Right(false)
		case ctrl && !alt && key.Rune == 'w':
			e.KillWordLeft()
		case ctrl && !alt && key.Rune == 'u':
			e.KillToLineStart()
		case ctrl && !alt && key.Rune == 'k':
			e.KillToLineEnd()
		case ctrl && !alt && key.Rune == 'y':
			e.Yank()
		case alt && !ctrl && key.Rune == 'b':
			e.WordLeft(false)
		case alt && !ctrl && key.Rune == 'f':
			e.WordRight(false)
		case alt && !ctrl && key.Rune == 'd':
			e.KillWordRight()
		case ctrl && (key.Rune == 'z' || key.Rune == 'Z') && shift:
			e.Redo()
		case ctrl && (key.Rune == 'z' || key.Rune == 'Z'):
			e.Undo()
		default:
			return false
		}
		return true
	}
	switch key.Code {
	case KeyBackspace:
		if ctrl || alt {
			e.KillWordLeft()
		} else {
			e.Backspace()
		}
	case KeyDelete:
		if ctrl {
			e.KillWordRight()
		} else {
			e.Delete()
		}
	case KeyLeft:
		if !shift && (ctrl || alt) {
			e.WordLeft(false)
		} else {
			e.Left(shift)
		}
	case KeyRight:
		if !shift && (ctrl || alt) {
			e.WordRight(false)
		} else {
			e.Right(shift)
		}
	case KeyHome:
		e.Home(shift)
	case KeyEnd:
		e.End(shift)
	default:
		return false
	}
	return true
}

func (w *settingsWindow) closeOrDiscard() settingsEffect {
	if len(w.drafts) == 0 {
		return settingsEffect{kind: effectClose}
	}
	w.discard, w.exitChoice = true, 2
	return settingsEffect{}
}

func (w *settingsWindow) discardKey(key Key) settingsEffect {
	switch {
	case key.Code == KeyEsc || key.IsChar('c'):
		w.discard = false
	case key.IsChar('s'):
		return w.apply()
	case key.IsChar('d'):
		return settingsEffect{kind: effectClose}
	case key.Code == KeyTab || key.Code == KeyRight || key.Code == KeyDown:
		w.exitChoice = (w.exitChoice + 1) % 3
	case key.Code == KeyBackTab || key.Code == KeyLeft || key.Code == KeyUp:
		w.exitChoice = (w.exitChoice + 2) % 3
	case key.Code == KeyEnter:
		switch w.exitChoice {
		case 0:
			return w.apply()
		case 1:
			return settingsEffect{kind: effectClose}
		}
		w.discard = false
	}
	return settingsEffect{}
}

func (w *settingsWindow) endSearch() {
	w.searching = false
	w.search.Clear()
}

// jumpTab moves to the next tab that holds a match.
func (w *settingsWindow) jumpTab(forward bool) {
	entries := w.entries()
	var tabs []int
	for _, entry := range entries {
		tabs = append(tabs, tabOf(entry))
	}
	slices.Sort(tabs)
	tabs = slices.Compact(tabs)
	if len(tabs) == 0 {
		return
	}
	at, found := slices.BinarySearch(tabs, w.group)
	if forward && found {
		at++
	} else if !forward {
		at--
	}
	w.group = tabs[(at+len(tabs))%len(tabs)]
	w.selected = slices.IndexFunc(entries, func(e *protocol.Setting) bool { return tabOf(e) == w.group })
}

// jumpToResult leaves the search at the selected setting.
func (w *settingsWindow) jumpToResult() {
	entries := w.entries()
	if w.selected >= len(entries) {
		return
	}
	entry := entries[w.selected]
	w.endSearch()
	w.group = tabOf(entry)
	w.section = max(0, slices.Index(w.sections(), settingSection(entry.Key)))
	key := entry.Key
	if w.catalogVisible() {
		for _, suffix := range []string{".agent_visible", ".invocation", ".user_visible"} {
			if name, ok := strings.CutSuffix(key, suffix); ok {
				key = name + ".enabled"
			}
		}
		w.selected = max(0, slices.IndexFunc(w.catalogRows(), func(r catalogRow) bool { return r.entry.Key == key }))
	} else {
		w.selected = max(0, slices.IndexFunc(w.entries(), func(e *protocol.Setting) bool { return e.Key == key }))
	}
	w.sectionFocus = false
}

func (w *settingsWindow) searchKey(key Key) settingsEffect {
	last := max(0, w.fieldCount()-1)
	switch key.Code {
	case KeyEsc:
		w.endSearch()
		w.selected = 0
	case KeyTab:
		w.jumpTab(true)
	case KeyBackTab:
		w.jumpTab(false)
	case KeyEnter:
		w.jumpToResult()
	case KeyUp:
		w.selected = max(0, w.selected-1)
	case KeyDown:
		w.selected = min(w.selected+1, last)
	case KeyHome:
		w.selected = 0
	case KeyEnd:
		w.selected = last
	case KeyPageUp:
		w.selected = max(0, w.selected-5)
	case KeyPageDown:
		w.selected = min(w.selected+5, last)
	default:
		if editorKey(&w.search, key, false, 64) {
			w.selected = 0
		}
	}
	return settingsEffect{}
}

// moveList wraps the selection of a menu.
func moveList(selected, count int, key Key, page bool) int {
	last := max(0, count-1)
	switch key.Code {
	case KeyUp, KeyBackTab:
		if selected == 0 {
			return last
		}
		return selected - 1
	case KeyDown, KeyTab:
		return (selected + 1) % max(1, count)
	case KeyHome:
		return 0
	case KeyEnd:
		return last
	case KeyPageUp:
		if page {
			return max(0, selected-5)
		}
	case KeyPageDown:
		if page {
			return min(selected+5, last)
		}
	}
	return selected
}

func filterRune(key Key) bool {
	return key.Code == KeyChar && !key.Ctrl() && !key.Alt() && !unicode.IsControl(key.Rune)
}

func dropLastRune(text string) string {
	_, size := utf8.DecodeLastRuneInString(text)
	return text[:len(text)-size]
}

func (w *settingsWindow) checksKey(key Key) settingsEffect {
	checks := w.checks
	visible := checks.visible()
	at := func() (int, bool) {
		if len(visible) == 0 {
			return 0, false
		}
		return visible[min(checks.selected, len(visible)-1)], true
	}
	switch {
	case key.Code == KeyEsc:
		w.checks = nil
	case key.IsChar(' ') && key.Mods == 0:
		if index, ok := at(); ok {
			checks.toggle(index)
		}
	case key.Code == KeyEnter:
		value := checks.values()
		if (protocol.SettingsUpdate{Changes: map[string]jsontext.Value{checks.key: value}}).Validate() != nil {
			w.message = "Invalid value. Check allowed choices, tokens, and bounds."
			break
		}
		if checks.note != "" {
			w.message = checks.note
		}
		w.drafts[checks.key] = value
		w.checks = nil
		return w.apply()
	case key.IsChar('p') && key.Mods == 0 && checks.key == "tools" && checks.filter == "":
		checks.cycleProfile()
	case key.Code == KeyBackspace:
		checks.filter, checks.selected = dropLastRune(checks.filter), 0
	case filterRune(key):
		checks.filter, checks.selected = checks.filter+string(key.Rune), 0
	default:
		checks.selected = moveList(checks.selected, len(visible), key, true)
	}
	return settingsEffect{}
}

func (w *settingsWindow) choiceKey(key Key) settingsEffect {
	menu := w.menu
	visible := menu.visible()
	switch {
	case key.Code == KeyEsc:
		w.menu = nil
	case key.Code == KeyEnter:
		if len(visible) > 0 {
			w.menu = nil
			return w.choose(menu, menu.choices[visible[min(menu.selected, len(visible)-1)]])
		}
	case key.Code == KeyBackspace:
		menu.filter, menu.selected = dropLastRune(menu.filter), 0
	case filterRune(key):
		menu.filter, menu.selected = menu.filter+string(key.Rune), 0
	default:
		menu.selected = moveList(menu.selected, len(visible), key, false)
	}
	return settingsEffect{}
}

func (w *settingsWindow) editingKey(key Key) settingsEffect {
	name, kind := w.editKey, w.kindOfKey(w.editKey)
	if name == "read_only_roots" && key.Code == KeyTab && key.Mods == 0 {
		w.completeSuggestion()
		return settingsEffect{}
	}
	switch key.Code {
	case KeyEsc:
		w.editor, w.message, w.suggestions, w.suggestion = nil, "", nil, 0
	case KeyEnter:
		return w.saveEdited(name, parseEdited(name, kind, w.editor.Text()))
	default:
		limit := 256
		if entry := w.entry(name); entry != nil && entry.MaxLength > 0 {
			limit = int(entry.MaxLength)
		}
		digits := (kind == "number" || kind == "quota-number") && name != "compact_after_tokens"
		if editorKey(w.editor, key, digits, limit) {
			w.message = ""
			w.refreshSuggestions()
		}
	}
	return settingsEffect{}
}

func (w *settingsWindow) restoreDefault() {
	entry := w.selectedSetting()
	if entry == nil || entry.Restriction != nil || w.confirmChoiceFirst(entry.Key, entry.Default) {
		return
	}
	w.drafts[entry.Key] = jsontext.Value("null")
	w.message = "Restore default ready. Press a to save it."
}

func (w *settingsWindow) browseKey(key Key) settingsEffect {
	if key.Mods == 0 && key.Code == KeyChar {
		if code, ok := map[rune]KeyCode{'h': KeyLeft, 'j': KeyDown, 'k': KeyUp, 'l': KeyRight}[key.Rune]; ok {
			key = Key{Code: code}
		}
	}
	if effect, used := w.extensionsKey(key); used {
		return effect
	}
	if effect, used := w.catalogKey(key); used {
		return effect
	}
	if w.navigate(key) {
		w.discard = false
		return w.usageEffect()
	}
	plain := func(r rune) bool { return key.Mods == 0 && key.IsChar(r) }
	switch {
	case key.Code == KeyEsc:
		return w.closeOrDiscard()
	case plain('m') && w.group == tabAuth:
		return settingsEffect{kind: effectModels}
	case plain('y') && w.group == tabExperimental:
		return w.toggleYolo()
	case plain('d'):
		w.details, w.detailScroll = !w.details, 0
	case plain('r') && w.usageVisible():
		w.usageRequested = true
		return settingsEffect{kind: effectUsage}
	case (key.IsChar(' ') || key.Code == KeyEnter) && w.usageVisible():
		if w.usageOpen == w.selected {
			w.usageOpen = -1
		} else if w.selected < len(w.usage) {
			w.usageOpen = w.selected
		}
	case plain('r'):
		w.restoreDefault()
	case plain('x') && !w.sectionFocus:
		if entry := w.selectedSetting(); entry != nil && entry.Restriction == nil &&
			(entry.Key == "pinned_model" || slices.Contains(protocol.DefaultModelKeys, entry.Key)) {
			w.drafts[entry.Key] = jsontext.Value("null")
			return w.apply()
		}
	case plain('a'):
		return w.apply()
	case key.Code == KeyEnter:
		if entry := w.selectedSetting(); entry != nil {
			return w.activate(entry)
		}
	}
	w.discard = false
	return w.usageEffect()
}

func (w *settingsWindow) key(key Key) settingsEffect {
	switch {
	case w.saving:
		if key.Code == KeyEsc {
			return settingsEffect{kind: effectClose}
		}
	case w.confirmKey != "":
		return w.confirmDialogKey(key)
	case w.discard:
		return w.discardKey(key)
	case w.searching:
		return w.searchKey(key)
	case w.checks != nil:
		return w.checksKey(key)
	case w.menu != nil:
		return w.choiceKey(key)
	case w.editor != nil:
		return w.editingKey(key)
	case (key.IsChar('f') || key.IsChar('\\') || key.IsChar('/')) && key.Mods == 0:
		w.searching, w.selected = true, 0
		w.search.Clear()
	default:
		return w.browseKey(key)
	}
	return settingsEffect{}
}

func (w *settingsWindow) paste(text string) {
	var target *Editor
	limit := searchLimit
	switch {
	case w.searching:
		target = &w.search
	case w.editor != nil:
		target, limit = w.editor, 256
		if entry := w.entry(w.editKey); entry != nil && entry.MaxLength > 0 {
			limit = int(entry.MaxLength)
		}
	default:
		return
	}
	for _, c := range text {
		if !unicode.IsControl(c) && utf8.RuneCountInString(target.Text()) < limit {
			target.Insert(c)
		}
	}
	w.refreshSuggestions()
}

func (w *settingsWindow) wheel(delta int) {
	switch {
	case w.checks != nil:
		key := Key{Code: KeyDown}
		if delta < 0 {
			key.Code = KeyUp
		}
		w.checks.selected = moveList(w.checks.selected, len(w.checks.visible()), key, false)
	case w.menu != nil:
		key := Key{Code: KeyDown}
		if delta < 0 {
			key.Code = KeyUp
		}
		w.menu.selected = moveList(w.menu.selected, len(w.menu.visible()), key, false)
	default:
		w.selected = min(max(w.selected+delta, 0), max(0, w.fieldCount()-1))
	}
}

func hitAt(hits []hit, x, y int) (hit, bool) {
	for index := len(hits) - 1; index >= 0; index-- {
		r := hits[index].rect
		if x >= r.X && x < r.X+r.Width && y >= r.Y && y < r.Y+r.Height {
			return hits[index], true
		}
	}
	return hit{}, false
}

// click selects the row under the pointer. A field row acts like Enter. An open
// menu stays modal.
func (w *settingsWindow) click(x, y int) settingsEffect {
	none := settingsEffect{}
	switch {
	case w.confirmKey != "":
		if target, ok := hitAt(w.choiceHits, x, y); ok {
			return w.answerConfirm(target.index == 1)
		}
		return settingsEffect{}
	case w.saving || w.discard || w.editor != nil:
		return none
	case w.checks != nil:
		if target, ok := hitAt(w.checkHits, x, y); ok {
			w.checks.selected = target.index
			if visible := w.checks.visible(); target.index < len(visible) {
				w.checks.toggle(visible[target.index])
			}
		}
		return none
	case w.menu != nil:
		if target, ok := hitAt(w.choiceHits, x, y); ok {
			w.menu.selected = target.index
			return w.choiceKey(Key{Code: KeyEnter})
		}
		return none
	}
	if target, ok := hitAt(w.tabHits, x, y); ok {
		w.openGroup(target.index)
		return none
	}
	if target, ok := hitAt(w.railHits, x, y); ok {
		w.section, w.selected, w.sectionFocus = target.index, 0, false
		return w.usageEffect()
	}
	target, ok := hitAt(w.fieldHits, x, y)
	if !ok {
		return none
	}
	w.selected, w.sectionFocus = target.index, false
	if w.catalogVisible() {
		if rows := w.catalogRows(); target.index < len(rows) && skillName(rows[target.index].entry.Key) != "" {
			agent, user := skillWidths(target.rect.Width)
			start := target.rect.X + max(0, target.rect.Width-agent-user)
			if x < start {
				return none
			}
			w.column = 0
			if x >= start+agent {
				w.column = 1
			}
			return w.toggleSkill(rows[target.index].entry, skillColumns[w.column])
		}
	}
	if w.extensionsVisible() || w.usageVisible() {
		return none
	}
	return w.key(Key{Code: KeyEnter})
}
