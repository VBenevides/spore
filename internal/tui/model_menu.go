package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"math"
	"slices"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// modelMeta is the display data of one model row.
type modelMeta struct {
	provider, model, detail string
	// current is the session model. configured means that the provider has an
	// account or a key. catalog marks a saved model that can be removed.
	current, configured, catalog bool
}

const modelInputLimit = 256

var reasoningLevels = []string{"none", "minimal", "low", "medium", "high", "xhigh", "max"}

// metadataText rejects endpoints, keys and token material.
func metadataText(value jsontext.Value, limit int) string {
	if value.Kind() != '"' {
		return ""
	}
	text := []rune(strings.Map(func(c rune) rune {
		if unicode.IsControl(c) {
			return -1
		}
		return c
	}, Sanitize(stringValue(value))))
	return strings.TrimSpace(string(text[:min(len(text), limit)]))
}

func safeMetadata(value jsontext.Value) string {
	text := metadataText(value, 32)
	lower := strings.ToLower(text)
	for _, word := range []string{"://", "endpoint", "api_key", "apikey", "key=", "token", "secret", "bearer", "authorization"} {
		if strings.Contains(lower, word) {
			return ""
		}
	}
	return text
}

func priceNumber(value float64) string {
	if value == math.Round(value) {
		return strconv.FormatUint(uint64(max(value, 0)), 10)
	}
	return strconv.FormatFloat(value, 'f', 2, 64)
}

// modelCost shows only the prices that the server sent.
func modelCost(value jsontext.Value) string {
	number := func(value jsontext.Value) (float64, bool) {
		if value.Kind() != '0' {
			return 0, false
		}
		n, err := strconv.ParseFloat(string(value), 64)
		return n, err == nil
	}
	switch value.Kind() {
	case '"':
		return metadataText(value, 32)
	case '0':
		if n, ok := number(value); ok {
			return "$" + priceNumber(n)
		}
	case '{':
		object, _ := snapshotObject(value)
		input, hasInput := number(object["input"])
		output, hasOutput := number(object["output"])
		switch {
		case hasInput && hasOutput:
			return "$" + priceNumber(input) + "/" + priceNumber(output)
		case hasInput:
			return "$" + priceNumber(input)
		case hasOutput:
			return "$0/" + priceNumber(output)
		}
	}
	return ""
}

func contextLabel(tokens uint64) string {
	switch {
	case tokens >= 1_000_000:
		millions := float64(tokens) / 1_000_000
		if math.Abs(millions-math.Round(millions)) < 0.05 {
			return fmt.Sprintf("%.0fM", millions)
		}
		return fmt.Sprintf("%.1fM", millions)
	case tokens >= 1000:
		return fmt.Sprintf("%dk", tokens/1000)
	}
	return strconv.FormatUint(tokens, 10)
}

func parseModelMeta(item map[string]jsontext.Value, provider, model string) *modelMeta {
	var parts []string
	window := snapshotUint(item["context_window"])
	if window == 0 {
		window = snapshotUint(item["context"])
	}
	if window > 0 {
		parts = append(parts, contextLabel(window))
	}
	if cost := modelCost(item["cost"]); cost != "" {
		parts = append(parts, cost)
	}
	if auth := firstOf(safeMetadata(item["auth"]), safeMetadata(item["billing"])); auth != "" {
		parts = append(parts, auth)
	}
	return &modelMeta{provider: provider, model: model, detail: strings.Join(parts, " · "),
		current: boolValue(item["current"]), configured: boolValue(item["configured"]), catalog: boolValue(item["catalog"])}
}

func modelMenu(value map[string]jsontext.Value) (*picker, string) {
	values, ok := snapshotArray(value["models"])
	if !ok {
		return nil, "Invalid menu response."
	}
	menu := &picker{kind: pickerModels, title: "Select model · API routes use API billing"}
	for _, raw := range values[:min(len(values), modelMenuLimit)] {
		item, ok := snapshotObject(raw)
		id, provider := stringValue(item["id"]), stringValue(item["provider"])
		if !ok || id == "" || provider == "" {
			continue
		}
		if boolValue(item["current"]) {
			menu.selected = len(menu.items)
		}
		var efforts []string
		for _, effort := range jsonArray(item["reasoning_efforts"]) {
			if level := stringValue(effort); slices.Contains(reasoningLevels, level) {
				efforts = append(efforts, level)
			}
		}
		menu.items = append(menu.items, pickerChoice{label: Sanitize(firstOf(stringValue(item["label"]), id)),
			efforts: efforts, model: parseModelMeta(item, provider, id), command: protocol.SelectModelCommand{Provider: provider, Model: id}})
	}
	if len(menu.items) == 0 {
		return nil, "No entries available."
	}
	return menu, ""
}

// openModels reads the models. decorate changes what a row does, and it runs
// again after a model is added or removed.
// openModels highlights the last focus that the new list holds.
func (a *app) openModels(command protocol.Command, focus *modelMeta, decorate func(*picker), earlier ...*modelMeta) error {
	return a.openMenu(command, func(value map[string]jsontext.Value) (*picker, string) {
		menu, problem := modelMenu(value)
		if menu == nil {
			return nil, problem
		}
		menu.decorate = decorate
		if decorate != nil {
			decorate(menu)
		}
		for _, previous := range earlier {
			menu.focusModel(previous)
		}
		menu.focusModel(focus)
		return menu, ""
	})
}

func isSubscription(provider string) bool { return authRank("auth."+provider) == 0 }

// providerRow is one row of the rail. An empty name is the "All" row.
type providerRow struct {
	name, section   string
	count           int
	current, active bool
}

// rail lists the providers, with subscription routes before API routes.
func (p *picker) providers() []providerRow {
	if p.kind != pickerModels {
		return nil
	}
	rows := []providerRow{{count: len(p.items)}}
	current := ""
	var found []providerRow
	for _, item := range p.items {
		if item.model == nil {
			continue
		}
		if item.model.current && current == "" {
			current = item.model.provider
		}
		index := slices.IndexFunc(found, func(row providerRow) bool { return row.name == item.model.provider })
		if index < 0 {
			found = append(found, providerRow{name: item.model.provider, active: item.model.configured})
			index = len(found) - 1
		}
		found[index].count++
	}
	for _, section := range []string{"Subscription", "API"} {
		for _, row := range found {
			if isSubscription(row.name) == (section == "Subscription") {
				row.section, row.current = section, row.name == current
				rows = append(rows, row)
			}
		}
	}
	return rows
}

// searchingAll is true when a search spans every provider.
func (p *picker) searchingAll() bool {
	return p.kind == pickerModels && (p.searching || p.filter != "")
}

func (p *picker) railFocused() bool {
	return p.kind == pickerModels && p.railFocus && !p.searchingAll()
}

func (p *picker) visibleModels() []int {
	query := strings.ToLower(p.filter)
	provider := ""
	if rows := p.providers(); !p.searchingAll() && p.rail < len(rows) {
		provider = rows[p.rail].name
	}
	var found []int
	for index, item := range p.items {
		switch {
		case p.searchingAll():
			text := item.label
			if item.model != nil {
				text += "\n" + item.model.provider + "\n" + item.model.model
			}
			if strings.Contains(strings.ToLower(text), query) {
				found = append(found, index)
			}
		case provider == "" || item.model != nil && item.model.provider == provider:
			found = append(found, index)
		}
	}
	return found
}

func (p *picker) selectedModel() *modelMeta {
	choice, _ := p.choice()
	return choice.model
}

// focusModel keeps the selection on one model across list changes.
func (p *picker) focusModel(focus *modelMeta) {
	visible := p.visible()
	if focus != nil {
		for position, index := range visible {
			model := p.items[index].model
			if model != nil && model.provider == focus.provider && model.model == focus.model {
				p.selected = position
				return
			}
		}
	}
	p.selected = min(p.selected, max(0, len(visible)-1))
}

func (p *picker) moveRail(to int) {
	focus := p.selectedModel()
	p.rail, p.selected = to, 0
	p.focusModel(focus)
}

func (p *picker) setSearch(searching bool) {
	focus := p.selectedModel()
	p.searching, p.filter, p.selected = searching, "", 0
	p.focusModel(focus)
}

// modelKey handles the keys that only the model menu has.
func (a *app) modelKey(key Key) bool {
	p := a.picker
	if key.Ctrl() && !key.Alt() && (key.IsChar('f') || key.IsChar('F')) {
		a.setFallback(key.IsChar('F') || key.Shift || key.Mods&KeyModShift != 0)
		return true
	}
	if key.Ctrl() || key.Alt() {
		return false
	}
	if p.searching {
		return false
	}
	if p.railFocused() {
		count := len(p.providers())
		switch key.Code {
		case KeyUp:
			p.moveRail((p.rail + count - 1) % count)
			return true
		case KeyDown:
			p.moveRail((p.rail + 1) % count)
			return true
		case KeyHome, KeyPageUp:
			p.moveRail(0)
			return true
		case KeyEnd, KeyPageDown:
			p.moveRail(count - 1)
			return true
		case KeyEnter:
			p.railFocus = false
			return true
		}
	}
	switch {
	case key.Code == KeyLeft || key.Code == KeyRight || key.Code == KeyTab || key.Code == KeyBackTab:
		if !p.searchingAll() {
			p.railFocus = !p.railFocus
		}
	case key.IsChar('+'):
		a.addModelMenu()
	case key.IsChar('d'):
		a.removeModel()
	default:
		return false
	}
	return true
}

func (a *app) setFallback(clear bool) {
	var route *string
	if !clear {
		model := a.picker.selectedModel()
		if a.picker.searching || a.picker.railFocused() || model == nil {
			return
		}
		text := model.provider + "/" + model.model
		route = &text
	}
	a.request(protocol.SetFallbackCommand{Route: route}, a.noteReply(func(value map[string]jsontext.Value) {
		a.state.setSnapshotField("fallback", value["fallback"])
		if route == nil {
			a.note("Fallback route cleared.")
		} else {
			a.note("Fallback route: " + *route)
		}
	}))
}

// removeModel asks before it deletes a saved model. Only the workspace catalog
// stores a model, so a discovered model has no delete path.
func (a *app) removeModel() {
	menu := a.picker
	choice, ok := menu.choice()
	switch {
	case !ok || choice.model == nil:
		a.note("No model is selected.")
		return
	case !choice.model.catalog:
		a.note("Only a model you added can be removed.")
		return
	}
	command := protocol.RemoveModelCommand{Provider: choice.model.provider, Model: choice.model.model}
	a.confirm = &confirmation{
		prompt: "Remove the saved model '" + choice.label + "' from this workspace?",
		accept: func() {
			if err := a.openModels(command, nil, menu.decorate); err != nil {
				a.noteError(err)
			}
		},
	}
}

// accountState is the sign-in state that an open settings window reports.
func (a *app) accountState(provider string) (string, bool) {
	if a.settings == nil {
		return "", false
	}
	entry := a.settings.entry("auth." + provider)
	if entry == nil || entry.Value.Kind() != '"' {
		return "", false
	}
	return stringValue(entry.Value), true
}

// addRoutes lists the providers that can take a model.
func (a *app) addRoutes() []string {
	var names, endpoints []string
	if a.settings != nil && a.settings.snapshot != nil {
		for _, entry := range a.settings.snapshot.Entries {
			if route, ok := strings.CutPrefix(entry.Key, "auth."); ok && strings.HasPrefix(route, protocol.EndpointPrefix) {
				endpoints = append(endpoints, route)
			}
		}
	}
	for _, provider := range protocol.Providers {
		// A model belongs to one named endpoint, not to the generic entry.
		if provider.Name != "openai-compatible" || len(endpoints) == 0 {
			names = append(names, provider.Name)
		}
	}
	names = append(names, endpoints...)
	signedIn := func(name string) bool {
		state, known := a.accountState(name)
		return !known || !strings.HasPrefix(state, "0 account") && state != "add an endpoint"
	}
	hinted := ""
	if a.settings != nil {
		if entry := a.settings.entry("default_models.primary"); entry != nil {
			object, _ := snapshotObject(entry.Value)
			hinted = stringValue(object["provider"])
		}
	}
	// With no signed-in route every row stays, so the menu can lead to a login.
	if slices.ContainsFunc(names, signedIn) {
		names = slices.DeleteFunc(names, func(name string) bool { return !signedIn(name) && name != hinted })
	}
	return names
}

func (a *app) providerLabel(name string) string {
	labels := map[string]string{
		"codex": "Codex · subscription", "claude": "Claude · subscription",
		"commandcode": "Command Code · API key", "commandcode-sub": "Command Code · subscription",
		"openai": "OpenAI · API billing", "openai-compatible": "OpenAI-compatible Endpoint",
		"anthropic": "Anthropic · API billing",
	}
	if label := labels[name]; label != "" {
		return label
	}
	if state, ok := a.accountState(name); ok {
		return name + " · " + state
	}
	return name
}

func (a *app) addModelMenu() {
	models := a.picker
	menu := &picker{kind: pickerProviders, title: "Add model · select Provider", back: models}
	for _, name := range a.addRoutes() {
		menu.items = append(menu.items, pickerChoice{label: Sanitize(a.providerLabel(name)), open: func() { a.addModelFor(menu, models, name) }})
	}
	a.picker = menu
}

// addModelFor offers the known models of a provider and a custom identifier.
func (a *app) addModelFor(providers, models *picker, provider string) {
	custom := &picker{kind: pickerModelInput, title: "Add model", provider: provider, back: providers, decorate: models.decorate, previous: models.selectedModel()}
	menu := &picker{kind: pickerProviders, title: "Add model · " + Sanitize(provider) + " · select Model", back: providers}
	seen := map[string]bool{}
	known := slices.Clone(models.items)
	known = slices.DeleteFunc(known, func(item pickerChoice) bool { return item.model == nil || item.model.provider != provider })
	slices.SortStableFunc(known, func(x, y pickerChoice) int { return strings.Compare(x.model.model, y.model.model) })
	for _, item := range known {
		model := item.model.model
		if !seen[model] {
			seen[model] = true
			menu.items = append(menu.items, pickerChoice{label: item.label, open: func() { a.addModel(provider, model, models.decorate, models.selectedModel()) }})
		}
	}
	if len(menu.items) == 0 {
		a.picker = custom
		return
	}
	custom.back = menu
	menu.items = append(menu.items, pickerChoice{label: "Type a custom model ID…", open: func() { custom.filter = ""; a.picker = custom }})
	a.picker = menu
}

func (a *app) addModel(provider, model string, decorate func(*picker), previous *modelMeta) {
	focus := &modelMeta{provider: provider, model: model}
	a.picker = nil
	if err := a.openModels(protocol.AddModelCommand{Provider: provider, Model: model}, focus, decorate, previous); err != nil {
		a.noteError(err)
	}
}

// modelInputKey edits the custom model identifier.
func (a *app) modelInputKey(key Key) {
	p := a.picker
	switch {
	case key.Code == KeyEsc || key.Ctrl() && key.IsChar('c'):
		a.picker = p.back
	case key.Code == KeyEnter:
		model := strings.TrimSpace(p.filter)
		if model == "" || len(model) > modelInputLimit || strings.ContainsFunc(model, func(c rune) bool { return unicode.IsSpace(c) || unicode.IsControl(c) }) {
			a.note("Enter a model identifier without spaces (at most 256 bytes).")
			return
		}
		a.addModel(p.provider, model, p.decorate, p.previous)
	case key.Code == KeyBackspace:
		p.filter = dropLastRune(p.filter)
	case filterRune(key):
		p.insert(string(key.Rune))
	}
}

func (a *app) drawModelInput(inner Rect, theme Theme) {
	p := a.picker
	q := pane{a.canvas, inner, theme.ASCII}
	q.text(0, "Add model · Provider: "+Sanitize(p.provider)+" · enter Model ID below", theme.Style(TokenText))
	q.text(1, "Enter saves this pair. Select the saved model to use it. Esc goes back.", theme.Style(TokenMuted))
	// The end of a long identifier stays visible.
	text := p.filter
	for DisplayWidth(text) >= inner.Width-7 && text != "" {
		_, size := utf8.DecodeRuneInString(text)
		text = text[size:]
	}
	q.line(3, PlainViewLine("Model: "+text, theme.Selected()))
	a.canvas.Screen.ShowCursor(inner.X+min(inner.Width-1, 7+DisplayWidth(text)), inner.Y+3)
	if len(a.state.Notes) > 0 {
		q.text(5, a.state.Notes[len(a.state.Notes)-1], theme.Style(TokenWarning))
	}
}

// drawModels draws the rail and the model rows.
func (a *app) drawModels(area Rect, theme Theme) {
	p := a.picker
	q := pane{a.canvas, area, theme.ASCII}
	visible := p.visible()
	selected := min(p.selected, max(0, len(visible)-1))
	position := 0
	if len(visible) > 0 {
		position = selected + 1
	}
	rows := p.providers()
	scope := fmt.Sprintf("%d results · all providers", len(visible))
	if !p.searchingAll() {
		name := "All"
		if p.rail < len(rows) && rows[p.rail].name != "" {
			name = rows[p.rail].name
		}
		scope = fmt.Sprintf("%d models · %s", len(visible), Sanitize(name))
	}
	q.text(0, fmt.Sprintf("%d/%d · %s", position, len(visible), scope), theme.Style(TokenCyan))
	body := q.sub(1, area.Height-1)
	current := "●"
	if theme.ASCII {
		current = "*"
	}
	list := body
	if !p.searchingAll() {
		width := max(1, min(min(max(area.Width/4, 10), 28), area.Width-10))
		rail := body
		rail.area.Width = width
		list.area.X, list.area.Width = area.X+width+1, max(0, area.Width-width-1)
		var lines []ViewLine
		at, section := 0, ""
		for index, row := range rows {
			if row.section != section {
				section = row.section
				lines = append(lines, PlainViewLine(section+":", theme.Style(TokenMuted)))
			}
			marker, mark, style := " ", " ", theme.Style(TokenText)
			if row.current {
				mark, style = current, theme.Style(TokenCyan)
			}
			if index == p.rail {
				at = len(lines)
				if p.railFocus {
					marker, style = theme.Marker(), theme.Selected()
				}
			}
			label := fmt.Sprintf("%s%s %s (%d)", marker, mark, Sanitize(firstOf(row.name, "All")), row.count)
			if row.active {
				label += " [A]"
			}
			lines = append(lines, PlainViewLine(ellipsize(label, width, theme.ASCII), style))
		}
		for row, start := 0, max(0, at-(rail.area.Height-1)); row < rail.area.Height && start+row < len(lines); row++ {
			rail.line(row, lines[start+row])
		}
	}
	if len(visible) == 0 {
		list.text(0, "No matching entries", theme.Style(TokenMuted))
		return
	}
	fallback := stringValue(a.state.Snapshot["fallback"])
	start := max(0, selected-(list.area.Height-1))
	for row := 0; row < list.area.Height && start+row < len(visible); row++ {
		item := p.items[visible[start+row]]
		marker, mark, style, label := " ", " ", theme.Style(TokenText), item.label
		if start+row == selected && !p.railFocused() {
			marker, style = theme.Marker(), theme.Selected()
		}
		if model := item.model; model != nil {
			if model.current {
				mark = current
			}
			if p.searchingAll() {
				label = Sanitize(model.provider) + " · " + label
			}
			if fallback == model.provider+"/"+model.model {
				if theme.ASCII {
					label += " · [F] fallback"
				} else {
					label += " · ⚡ fallback"
				}
			}
			if model.detail != "" {
				label += " · " + model.detail
			}
		}
		list.text(row, marker+mark+" "+label, style)
	}
}
