package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

// pane draws clipped rows inside one area.
type pane struct {
	canvas Canvas
	area   Rect
	ascii  bool
}

func (p pane) line(row int, line ViewLine) {
	if row >= 0 && row < p.area.Height && p.area.Width > 0 {
		p.canvas.drawPatched(p.area.X, p.area.Y+row, p.area.Width, line)
	}
}

func (p pane) text(row int, text string, style tcell.Style) {
	p.line(row, PlainViewLine(ellipsize(text, p.area.Width, p.ascii), style))
}

func (p pane) sub(y, height int) pane {
	p.area = Rect{p.area.X, p.area.Y + y, p.area.Width, max(0, min(height, p.area.Height-y))}
	return p
}

func (p pane) rowRect(row int) Rect { return Rect{p.area.X, p.area.Y + row, p.area.Width, 1} }

func padRight(text string, width int) string {
	return text + strings.Repeat(" ", max(0, width-DisplayWidth(text)))
}

// alignPair puts a label on the left and its value on the right.
func alignPair(left, right string, width int, ascii bool) string {
	if width <= 0 {
		return ""
	}
	left = ellipsize(left, min(max(width-8, width/2, 1), width), ascii)
	used := DisplayWidth(left)
	if used >= width {
		return left
	}
	right = ellipsize(right, max(1, width-used-1), ascii)
	return left + strings.Repeat(" ", max(0, width-used-DisplayWidth(right))) + right
}

func settingsRect(screen Rect) Rect {
	return PanelBelow(screen, min(max(screen.Height-16, 18), 30), ModalReservedTop)
}

func (a *app) drawSettings(screen Rect, theme Theme) {
	w := a.settings
	w.yolo = nil
	if raw := a.state.Snapshot["yolo"]; raw.Kind() == 't' || raw.Kind() == 'f' {
		on := raw.Kind() == 't'
		w.yolo = &on
	}
	w.tabHits, w.railHits, w.fieldHits, w.checkHits, w.choiceHits = nil, nil, nil, nil, nil
	a.canvas.Screen.HideCursor()
	title := "Settings"
	if len(w.drafts) > 0 {
		title = "Settings * unsaved"
	}
	inner := drawPanel(a.canvas, settingsRect(screen), title, theme, TokenBorder)
	p := pane{a.canvas, inner, theme.ASCII}
	muted := theme.Style(TokenMuted)
	if inner.Width < 20 || inner.Height < 6 {
		for row, text := range wrapText("Settings: terminal too small. Resize or Esc.", inner.Width) {
			p.text(row, text, theme.Style(TokenText))
		}
		return
	}
	detail := 0
	if w.details {
		detail = min(max(inner.Height-8, 0), 6)
	}
	editor := 1
	if w.editor != nil {
		editor = 7
	}
	// Tabs, divider, body, details, editor, description, hint, actions.
	body := max(1, inner.Height-2-detail-editor-4)
	w.drawTabs(p.sub(0, 1), theme)
	p.text(1, strings.Repeat(theme.Separator(), inner.Width), theme.Style(TokenDivider))
	a.drawSettingsBody(p.sub(2, body), theme)
	selected := w.selectedSetting()
	y := 2 + body
	if detail > 0 && selected != nil {
		w.drawDetails(p.sub(y, detail), theme, selected)
	}
	y += detail
	if w.editor != nil {
		w.drawEditor(p.sub(y, editor), theme)
	} else if w.install.Name != "" {
		p.text(y, w.install.line(inner.Width), muted)
	} else if w.saving {
		p.text(y, "Saving...", muted)
	} else {
		p.text(y, w.message, muted)
	}
	y += editor
	for index, row := range textRows(w.description(selected), inner.Width, muted) {
		if index < 2 {
			p.line(y+index, row)
		}
	}
	p.text(y+2, "Enter change · Tab sections · hjkl arrows · f or \\ Search · Esc close", muted)
	save := theme.Style(TokenTeal)
	if len(w.drafts) > 0 {
		save = theme.Selected()
	}
	actions := " · r Default · d Details"
	switch {
	case w.extensionsVisible():
		actions = " · i Install · t Toggle"
	case w.usageVisible():
		actions = " · r Refresh · Space account details"
	case w.catalogVisible() && w.activeSection() == "Skills":
		actions = " · Space Details · ←/→ Checkbox · Enter Toggle"
	case w.catalogVisible():
		actions = " · Space Details · Enter/click Change"
	}
	p.line(y+3, ViewLine{{"a Save", save}, {actions, muted}})
	switch {
	case w.menu != nil:
		a.drawChoiceMenu(screen, theme)
	case w.checks != nil:
		a.drawCheckMenu(screen, theme)
	}
	if w.discard {
		a.drawDiscard(screen, theme)
	}
	if w.confirmKey != "" {
		a.drawConfirm(screen, theme)
	}
}

// drawTabs narrows the gaps before it drops a tab.
func (w *settingsWindow) drawTabs(p pane, theme Theme) {
	needed := 2 * (len(settingsTabs) - 1)
	for _, label := range settingsTabs {
		needed += DisplayWidth(label) + 2
	}
	tight := needed > p.area.Width
	var counts [8]int
	if w.searching {
		for _, entry := range w.entries() {
			counts[tabOf(entry)]++
		}
	}
	var line ViewLine
	x := p.area.X
	add := func(text string, style tcell.Style) {
		line = append(line, ViewSpan{text, style})
		x += DisplayWidth(text)
	}
	for index, label := range settingsTabs {
		marker, style := "  ", theme.Style(TokenMuted)
		if index == w.group {
			marker, style = theme.Marker(), theme.Accent()
		}
		if tight {
			marker = " "
		}
		text := marker + label
		if w.searching {
			text += fmt.Sprintf(" (%d)", counts[index])
		}
		if available := p.area.X + p.area.Width - x; available > 0 {
			w.tabHits = append(w.tabHits, hit{index, Rect{x, p.area.Y, min(DisplayWidth(text), available), 1}})
		}
		add(text, style)
		if index+1 < len(settingsTabs) {
			gap := "  "
			if tight {
				gap = " "
			}
			add(gap, theme.Style(TokenMuted))
		}
	}
	p.line(0, line)
}

func (a *app) drawSettingsBody(p pane, theme Theme) {
	w := a.settings
	if w.searching {
		a.drawSettingsFields(p, theme)
		return
	}
	rail := min(min(max(p.area.Width/4, 20), 26), max(0, p.area.Width-24))
	if rail < 14 {
		rail = min(max(0, p.area.Width-1), 14)
	}
	sections := w.sections()
	left := p
	left.area.Width = rail
	if len(sections) == 0 {
		text := "No sections"
		if w.snapshot == nil {
			text = "Loading settings..."
		}
		left.text(0, text, theme.Style(TokenMuted))
	}
	for index, name := range sections[:min(len(sections), p.area.Height)] {
		marker, style := " ", theme.Style(TokenMuted)
		if index == min(w.section, len(sections)-1) {
			marker, style = theme.Marker(), theme.Style(TokenCyan)
			if w.sectionFocus {
				style = theme.Selected()
			}
		}
		left.text(index, marker+name, style)
		w.railHits = append(w.railHits, hit{index, left.rowRect(index)})
	}
	separator := "│"
	if theme.ASCII {
		separator = "|"
	}
	// The previous client marks the column on the first row only.
	if p.area.Height > 0 {
		a.canvas.drawPatched(p.area.X+rail, p.area.Y, 1, PlainViewLine(separator, theme.Style(TokenDivider)))
	}
	right := p
	right.area.X, right.area.Width = p.area.X+rail+1, max(0, p.area.Width-rail-1)
	a.drawSettingsFields(right, theme)
}

func (a *app) drawSettingsFields(p pane, theme Theme) {
	w := a.settings
	muted := theme.Style(TokenMuted)
	switch {
	case w.extensionsVisible():
		w.drawExtensions(p, theme)
		return
	case w.catalogVisible():
		w.drawCatalog(p, theme)
		return
	case w.usageVisible():
		if !w.usageLoaded {
			p.text(0, "Loading account quotas...", muted)
			return
		}
		footer := "↑↓ scroll · Space details · r refresh"
		if theme.ASCII {
			footer = "arrows scroll | Space details | r refresh"
		}
		w.fieldHits = append(w.fieldHits, a.drawUsage(p.area, theme, w.usage, w.selected, w.usageOpen, footer)...)
		return
	}
	entries := w.entries()
	preview := !w.searching && w.group == tabInterface && w.activeSection() == "Interface"
	list := p
	if preview {
		list = p.sub(0, max(0, min(len(entries), p.area.Height-4)))
		preferences := a.state.Preferences
		preferences.StatusSegments = slices.Clone(preferences.StatusSegments)
		if w.snapshot != nil {
			type row struct {
				Key   string         `json:"key"`
				Value jsontext.Value `json:"value"`
			}
			var rows []row
			for index := range w.snapshot.Entries {
				entry := &w.snapshot.Entries[index]
				rows = append(rows, row{entry.Key, w.valueOf(entry)})
			}
			preferences.Read(jsonOf(map[string]any{"entries": rows}))
		}
		draft := preferences.ThemeValue()
		at := list.area.Height
		p.text(at, "Preview", draft.Style(TokenMuted))
		for index, row := range PreviewFooterRows(a.state, preferences, p.area.Width, time.Now()) {
			line := ViewLine{}
			for _, piece := range row.pieces {
				line = append(line, ViewSpan{piece.text, draft.Style(piece.token)})
			}
			p.line(at+1+index, line)
		}
	}
	w.drawFieldList(list, theme, entries)
}

func (w *settingsWindow) fieldValue(entry *protocol.Setting) string {
	value := w.effective(entry)
	switch {
	case entry.Key == "tools":
		return toolsSummary(value)
	case strings.HasPrefix(entry.Key, "quota.") && isNull(value), entry.Key == "container_image" && stringValue(value) == "":
		return "none"
	case entry.Key == "yolo":
		on := value.Kind() == 't'
		if w.yolo != nil {
			on = *w.yolo
		}
		if on {
			return "on"
		}
		return "off"
	}
	return settingValueLabel(entry.Key, value)
}

func (w *settingsWindow) drawFieldList(p pane, theme Theme, entries []*protocol.Setting) {
	if len(entries) == 0 {
		message := "No editable controls in this section."
		if w.snapshot == nil {
			message = "Loading settings..."
		} else if w.searching {
			message = fmt.Sprintf("No settings match \"%s\". Esc clears search.", w.search.Text())
		}
		p.text(0, message, theme.Style(TokenMuted))
		return
	}
	selected := min(w.selected, len(entries)-1)
	// The provider list has a heading for each sign-in kind.
	headings := map[int]string{}
	if !w.searching && !slices.ContainsFunc(entries, func(e *protocol.Setting) bool { return !strings.HasPrefix(e.Key, "auth.") }) {
		last := -1
		for index, entry := range entries {
			if rank := authRank(entry.Key); rank != last {
				last = rank
				headings[index] = []string{"Subscription:", "API:"}[rank]
			}
		}
	}
	visual := func(index int) int {
		row := index
		for at := range headings {
			if at <= index {
				row++
			}
		}
		return row
	}
	top := visual(selected) - max(0, p.area.Height-1)
	start := 0
	for start < selected && visual(start) < top {
		start++
	}
	row := 0
	for index := start; index < len(entries) && row < p.area.Height; index++ {
		if heading := headings[index]; heading != "" {
			p.text(row, heading, theme.Style(TokenMuted))
			if row++; row >= p.area.Height {
				break
			}
		}
		entry := entries[index]
		marker, style := " ", theme.Style(TokenText)
		if entry.Restriction != nil {
			style = theme.Style(TokenDisabled)
		}
		if index == selected {
			marker, style = theme.Marker(), theme.Selected()
		}
		left := marker + " "
		if w.searching {
			left += settingsTabs[tabOf(entry)] + " · " + settingSection(entry.Key) + " · "
		}
		right := w.fieldValue(entry)
		if w.changed(entry) {
			right += " [unsaved]"
		}
		if entry.Restriction != nil && !strings.HasPrefix(entry.Key, "auth.") {
			if kindOf(entry) == "read-only" {
				right += " [read-only]"
			} else {
				right += " [n/a]"
			}
		}
		p.line(row, PlainViewLine(alignPair(left+settingLabel(entry.Key), right, p.area.Width, theme.ASCII), style))
		w.fieldHits = append(w.fieldHits, hit{index, p.rowRect(row)})
		row++
	}
}

func skillWidths(width int) (int, int) {
	if width >= 42 {
		return 16, 12
	}
	return 5, 5
}

func catalogPair(left, right string, width int, ascii bool) string {
	right = ellipsize(right, max(1, width), ascii)
	left = ellipsize(left, max(1, width-DisplayWidth(right)-1), ascii)
	return left + strings.Repeat(" ", max(0, width-DisplayWidth(left)-DisplayWidth(right))) + right
}

func checkbox(checked bool) string {
	if checked {
		return "[x]"
	}
	return "[ ]"
}

var toolDescriptions = map[string]string{
	"read":               "Read files and list directories without changing them.",
	"write":              "Create or replace a file. File permissions and approval policy still apply.",
	"edit":               "Apply exact replacements to previously read file ranges.",
	"bash":               "Run shell commands inside the configured execution boundary.",
	"jobs":               "Start, inspect, await, or cancel managed commands.",
	"service":            "Start or stop daemons that run across turns and end with the session.",
	"discover_resources": "Find and load tool schemas, skills, templates, and reference text. Loading grants no execution permission.",
	"checks":             "Run configured or detected compiler, test, and lint commands through jobs.",
	"search":             "Search workspace content.",
	"ast_search":         "Search source code by syntax structure.",
	"lsp":                "Inspect language-server symbols, diagnostics, and navigation results.",
	"debugger":           "Inspect a program through the configured debugger.",
	"browser_use":        "Headless browser for the session. Needs the Browser extension.",
	"computer_use":       "See and control your Sway or GNOME desktop, outside the sandbox.",
	"code_worker":        "Run a bounded coding task with a worker.",
	"ask_user_question":  "Ask the user a structured question with selectable answers.",
	"mcp":                "Use configured Model Context Protocol services. Each call still needs authorization.",
	"web_search":         "Search web terms or directly read one public HTTPS URL. Network policy still applies.",
}

func (w *settingsWindow) rowStatus(row catalogRow, width int, selected bool) string {
	entry := row.entry
	value := w.effective(entry)
	status := ""
	switch {
	case row.tool != "":
		status = checkbox(slices.ContainsFunc(jsonArray(value), func(item jsontext.Value) bool { return stringValue(item) == row.tool }))
	case skillName(entry.Key) != "":
		agentWidth, userWidth := skillWidths(width)
		boxes := []string{checkbox(w.skillVisible(entry, "agent_visible")), checkbox(w.skillVisible(entry, "user_visible"))}
		if selected {
			boxes[w.column] = ">" + boxes[w.column]
		}
		status = padRight(boxes[0], agentWidth) + padRight(boxes[1], userWidth)
	case entry.Key == "tools":
		status = toolsSummary(value) + "  [select]"
	default:
		status = settingValueLabel(entry.Key, value)
	}
	if entry.Restriction != nil && (!selected || skillName(entry.Key) == "") {
		status += " · Unavailable"
	}
	return status
}

func (w *settingsWindow) rowDetails(row catalogRow) string {
	entry := row.entry
	description := entry.Description
	if row.tool != "" {
		description = firstOf(toolDescriptions[row.tool], "Optional tool. The configured sandbox, grants, and approval policy still apply.")
	}
	if name := skillName(entry.Key); name != "" {
		current := "unknown"
		if other := w.entry("skills." + name + ".invocation"); other != nil && other.Value.Kind() == '"' {
			current = stringValue(other.Value)
		}
		description += fmt.Sprintf("\nNext launch: Agent visible: %s · User visible: %s. Frontmatter can restrict agent invocation.\nCurrent invocation: %s.\nInvocation controls do not block file reads; sandbox and approval rules govern those.",
			checkbox(w.skillVisible(entry, "agent_visible")), checkbox(w.skillVisible(entry, "user_visible")), current)
	}
	restriction := "Sandbox and approval policy remain in force."
	if entry.Restriction != nil {
		restriction = *entry.Restriction
	}
	return fmt.Sprintf("%s\nSource: %s · Applies: %s\n%s", description, entry.Source, entry.Application, restriction)
}

func (w *settingsWindow) drawCatalog(p pane, theme Theme) {
	rows := w.catalogRows()
	extraEnabled := false
	if entry := w.entry("tools"); entry != nil {
		extraEnabled = slices.ContainsFunc(jsonArray(w.effective(entry)), func(item jsontext.Value) bool {
			return stringValue(item) == "discover_resources"
		})
	}
	selected := min(w.selected, max(0, len(rows)-1))
	width := p.area.Width
	muted := theme.Style(TokenMuted)
	var lines []ViewLine
	add := func(text string, style tcell.Style) { lines = append(lines, PlainViewLine(text, style)) }
	if w.activeSection() == "Skills" {
		add("Next-launch visibility · Space: details and current access", muted)
		add("", muted)
	}
	starts := make([]int, len(rows))
	selectedStart, selectedEnd, heading := 0, 0, ""
	for index, row := range rows {
		if group := row.group(); group != heading {
			if len(lines) > 0 {
				add("", muted)
			}
			heading = group
			if group == "Extra Tools" {
				group = extraToolsHeading(extraEnabled)
			}
			add(Sanitize(group), muted)
			if skillName(row.entry.Key) != "" {
				agent, user := skillWidths(width)
				labels := []string{"AI", "User"}
				if width >= 42 {
					labels = []string{"Agent visible", "User visible"}
				}
				add(catalogPair("  Name", padRight(labels[0], agent)+padRight(labels[1], user), width, theme.ASCII), muted)
			}
		}
		starts[index] = len(lines)
		title := Sanitize(row.name())
		changed := w.changed(row.entry)
		if name := skillName(row.entry.Key); name != "" {
			for _, field := range skillColumns {
				if other := w.entry("skills." + name + "." + field); other != nil {
					changed = changed || w.changed(other)
				}
			}
		}
		if changed {
			title += " *"
		}
		marker, style := " ", theme.Style(TokenText)
		if row.tool != "" && row.tool != "discover_resources" && toolGroup(row.tool) == "Extra Tools" && !extraEnabled {
			style = theme.Style(TokenDisabled)
		}
		if index == selected {
			marker, style = theme.Marker(), theme.Selected()
			selectedStart = len(lines)
		}
		add(catalogPair(marker+" "+title, w.rowStatus(row, width, index == selected), width, theme.ASCII), style)
		if w.expanded[row.id()] {
			for _, line := range textLines(Sanitize(w.rowDetails(row))) {
				for _, part := range WordWrapLine(PlainViewLine(line, muted), max(1, width-4)) {
					lines = append(lines, append(ViewLine{{"    ", muted}}, part...))
				}
			}
		}
		if index == selected {
			selectedEnd = len(lines)
		}
	}
	start := min(max(0, selectedEnd-p.area.Height), selectedStart)
	for index, at := range starts {
		if y := at - start; y >= 0 && y < p.area.Height {
			w.fieldHits = append(w.fieldHits, hit{index, p.rowRect(y)})
		}
	}
	for y := 0; y < p.area.Height && start+y < len(lines); y++ {
		p.line(y, lines[start+y])
	}
}

func (w *settingsWindow) drawExtensions(p pane, theme Theme) {
	entries := w.entries()
	name, flags := 7, []int{7, 9, 7}
	description := max(0, p.area.Width-name-flags[0]-flags[1]-flags[2]-4)
	row := func(cells ...string) string {
		widths := []int{name, description, flags[0], flags[1], flags[2]}
		var parts []string
		for index, cell := range cells {
			if widths[index] == 0 {
				parts = append(parts, "")
				continue
			}
			parts = append(parts, padRight(ellipsize(cell, widths[index], theme.ASCII), widths[index]))
		}
		return strings.Join(parts, " ")
	}
	mark := func(on bool) string {
		switch {
		case theme.ASCII:
			return checkbox(on)
		case on:
			return "✓"
		}
		return "X"
	}
	p.text(0, row("Name", "Description", "Default", "Installed", "Enabled"), theme.Style(TokenMuted))
	if len(entries) == 0 {
		message := "No extension settings available."
		if w.snapshot == nil {
			message = "Loading extension settings..."
		}
		p.text(1, message, theme.Style(TokenMuted))
	}
	for index, entry := range entries[:min(len(entries), max(0, p.area.Height-1))] {
		style := theme.Style(TokenText)
		if index == w.selected && !w.sectionFocus {
			style = theme.Selected()
		}
		p.text(index+1, row(extensionTitles[slices.Index(extensionKeys, entry.Key)], Sanitize(entry.Description),
			mark(entry.Default.Kind() == 't'), mark(w.installed(entry.Key)), mark(w.effective(entry).Kind() == 't')), style)
		w.fieldHits = append(w.fieldHits, hit{index, p.rowRect(index + 1)})
	}
}

func (w *settingsWindow) drawDetails(p pane, theme Theme, entry *protocol.Setting) {
	saved := "not saved"
	if !isNull(entry.Saved) {
		saved = string(entry.Saved)
	}
	restriction := "Startup defaults take effect when the server restarts."
	if entry.Restriction != nil {
		restriction = *entry.Restriction
	}
	rows := textRows(fmt.Sprintf("Source: %s\nScope: %s\nApplies: %s\nSaved default: %s\n%s\nActive: %s",
		entry.Source, entry.Scope, entry.Application, saved, restriction, w.effective(entry)), p.area.Width, theme.Style(TokenMuted))
	w.detailScroll = min(w.detailScroll, max(0, len(rows)-p.area.Height))
	for y := 0; y < p.area.Height && w.detailScroll+y < len(rows); y++ {
		p.line(y, rows[w.detailScroll+y])
	}
}

// description explains the selected setting, its risk or the path suggestions.
func (w *settingsWindow) description(selected *protocol.Setting) string {
	if w.editor != nil && w.editKey == "read_only_roots" && len(w.suggestions) > 0 {
		var rows []string
		for _, suggestion := range w.suggestions[:min(len(w.suggestions), 2)] {
			rows = append(rows, "Tab: "+suggestion)
		}
		return strings.Join(rows, "\n")
	}
	switch {
	case selected == nil && w.searching:
		return "No settings match. Backspace or Esc clears search."
	case selected == nil && w.snapshot == nil:
		return "Loading settings..."
	case selected == nil:
		return "No settings in this section. Press / to search all settings."
	}
	text := selected.Description
	if name := w.entry("git.name"); strings.HasPrefix(selected.Key, "git.") && name != nil {
		if value := w.effective(name); value.Kind() == '"' && stringValue(value) == "" {
			text = "Warning: Git name is empty. Git may reject commits. " + text
		}
	}
	if w.changed(selected) && selected.Confirmation != nil {
		text += " Risk: " + *selected.Confirmation
	}
	return text
}

// drawEditor shows the value with a visible cursor cell.
func (w *settingsWindow) drawEditor(p pane, theme Theme) {
	if p.area.Height <= 0 {
		return
	}
	inner := drawPanel(p.canvas, p.area, "Edit "+protocol.Title(w.editKey), theme, TokenEmerald)
	q := pane{p.canvas, inner, theme.ASCII}
	const label = "Value: "
	available := inner.Width - len(label)
	if available <= 0 || inner.Height <= 0 {
		return
	}
	text := []rune(w.editor.Text())
	cursor := min(w.editor.Cursor(), len(text))
	width := func(runes []rune) int { return DisplayWidth(string(runes)) }
	// Drop leading characters so that the cursor stays visible.
	start := 0
	for start < cursor && width(text[start:cursor]) >= available {
		start++
	}
	under := " "
	if cursor < len(text) && !unicode.IsControl(text[cursor]) && width(text[start:cursor])+DisplayWidth(string(text[cursor])) <= available {
		under = string(text[cursor])
	}
	after := ""
	if cursor+1 < len(text) {
		after = string(text[cursor+1:])
	}
	bright := theme.Style(TokenTextBright)
	q.line(0, ViewLine{{label, theme.Style(TokenMuted)}, {Sanitize(string(text[start:cursor])), bright}, {under, theme.Selected()}, {Sanitize(after), bright}})
	p.canvas.Screen.ShowCursor(min(inner.X+len(label)+width(text[start:cursor]), inner.X+inner.Width-1), inner.Y)
	if inner.Height < 2 {
		return
	}
	hint := "Enter save · Esc cancel"
	if w.editKey == "read_only_roots" {
		hint = "Tab next · comma-separated · Enter save · Esc cancel"
	}
	q.text(inner.Height-1, hint, theme.Style(TokenMuted))
	middle := q.sub(1, inner.Height-2)
	switch {
	case w.message != "":
		for index, row := range textRows(w.message, inner.Width, theme.Style(TokenWarning)) {
			middle.line(index, row)
		}
	case w.editKey == "read_only_roots" && len(w.suggestions) > 0:
		total := len(w.suggestions)
		visible := min(middle.area.Height, 3, total)
		active := w.suggestion % total
		first := min(max(0, active-(visible-1)), total-visible)
		for slot := range visible {
			index := first + slot
			count := fmt.Sprintf("  %d/%d", index+1, total)
			if index == active {
				middle.line(slot, ViewLine{{theme.Marker() + " ", theme.Selected()}, {Sanitize(w.suggestions[index]), theme.Selected()}, {count, theme.Style(TokenMuted)}})
			} else {
				middle.text(slot, "  "+w.suggestions[index]+count, theme.Style(TokenMuted))
			}
		}
	}
}

func (a *app) drawChoiceMenu(screen Rect, theme Theme) {
	w, menu := a.settings, a.settings.menu
	visible := menu.visible()
	selected := min(menu.selected, max(0, len(visible)-1))
	title := fmt.Sprintf("%s (%d)", menu.title, len(menu.choices))
	if menu.filter != "" {
		title = fmt.Sprintf("%s (%d/%d)", menu.title, len(visible), len(menu.choices))
	}
	rect := PanelBelow(screen, max(len(visible)+6, 7), ModalReservedTop)
	p := pane{a.canvas, drawPanel(a.canvas, rect, title, theme, TokenCyan), theme.ASCII}
	muted := theme.Style(TokenMuted)
	p.text(0, "Filter: "+menu.filter, muted)
	capacity := max(1, p.area.Height-3)
	start := max(0, selected-(capacity-1))
	if len(visible) == 0 {
		p.text(1, "No matching choices", muted)
	}
	row := 1
	for position := start; position < len(visible) && position < start+capacity; position++ {
		index := visible[position]
		marker, style, current := " ", theme.Style(TokenText), ""
		if position == selected {
			marker, style = theme.Marker(), theme.Selected()
		}
		if index == menu.current {
			current = "  current"
		}
		p.text(row, marker+" "+settingValueLabel(menu.key, menu.choices[index])+current, style)
		w.choiceHits = append(w.choiceHits, hit{position, p.rowRect(row)})
		row++
	}
	p.text(max(row, 2), "↑↓ move · Enter select · Esc back", muted)
}

func (a *app) drawCheckMenu(screen Rect, theme Theme) {
	w, menu := a.settings, a.settings.checks
	visible := menu.visible()
	selected := min(menu.selected, max(0, len(visible)-1))
	extras, checked := 0, 0
	for _, index := range visible {
		if menu.sectionStart(index) != "" {
			extras++
		}
	}
	for _, on := range menu.checked {
		if on {
			checked++
		}
	}
	if menu.key == "tools" {
		extras++
	}
	if menu.note != "" {
		extras++
	}
	title := fmt.Sprintf("%s (%d) · %d selected", menu.title, len(menu.choices), checked)
	if menu.filter != "" {
		title = fmt.Sprintf("%s (%d/%d) · %d selected", menu.title, len(visible), len(menu.choices), checked)
	}
	rect := PanelBelow(screen, max(len(visible)+7+extras, 8), ModalReservedTop)
	p := pane{a.canvas, drawPanel(a.canvas, rect, title, theme, TokenCyan), theme.ASCII}
	muted := theme.Style(TokenMuted)
	p.text(0, "Filter: "+menu.filter, muted)
	row := 1
	if menu.key == "tools" {
		p.text(row, "Profile: "+menu.profile(), theme.Style(TokenCyan))
		row++
	}
	capacity := max(1, p.area.Height-4-extras)
	start := max(0, selected-(capacity-1))
	if len(visible) == 0 {
		p.text(row, "No matching choices", muted)
		row++
	}
	for position := start; position < len(visible) && position < start+capacity; position++ {
		index := visible[position]
		if heading := menu.sectionStart(index); heading != "" {
			p.text(row, heading, muted)
			row++
		}
		marker, style := " ", theme.Style(TokenText)
		if !menu.rowEnabled(index) {
			style = muted
		}
		if position == selected {
			marker, style = theme.Marker(), theme.Selected()
		}
		p.text(row, marker+" "+checkbox(menu.checked[index])+" "+protocol.DisplayValue(menu.choices[index]), style)
		w.checkHits = append(w.checkHits, hit{position, p.rowRect(row)})
		row++
	}
	if menu.note != "" {
		p.text(row, menu.note, theme.Style(TokenWarning))
		row++
	}
	hint := "Space toggle · Enter apply · Esc cancel"
	if menu.key == "tools" {
		hint = "Space toggle · p profile · Enter apply · Esc cancel"
	}
	p.text(row, hint, muted)
}

func (a *app) drawDiscard(screen Rect, theme Theme) {
	w := a.settings
	p := pane{a.canvas, drawPanel(a.canvas, PanelBelow(screen, 9, ModalReservedTop), "Unsaved edits", theme, TokenWarning), theme.ASCII}
	p.text(0, "Save changes, discard them, or continue editing?", theme.Style(TokenText))
	for index, label := range []string{"s Save", "d Discard", "c Continue editing (Esc)"} {
		marker, style := " ", theme.Style(TokenText)
		if index == w.exitChoice {
			marker, style = theme.Marker(), theme.Selected()
		}
		p.text(index+1, marker+" "+label, style)
	}
}
