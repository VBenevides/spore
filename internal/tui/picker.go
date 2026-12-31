package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	sessionMenuLimit = 128
	modelMenuLimit   = 2048
	filterRuneLimit  = 128
	menuFieldRunes   = 80
	menuPanelRows    = 22
)

type pickerKind int

const (
	pickerWaiting pickerKind = iota
	pickerSessions
	pickerTrash
	pickerModels
	pickerTree
	pickerRewind
	pickerLogin
	pickerGoals
	pickerAccounts
	pickerThinking
	pickerProviders
	pickerModelInput
	pickerProfiling
)

// pickerChoice is one menu row. A nil command only closes the menu.
type pickerChoice struct {
	label   string
	command protocol.Command
	// open acts in the client instead of sending a command.
	open func()
	// detail, key and locked describe a goal template or an account.
	detail, key string
	locked      bool
	// efforts lists the thinking levels of a model row.
	efforts []string
	model   *modelMeta
}

// picker is the open selection menu.
type picker struct {
	kind      pickerKind
	title     string
	items     []pickerChoice
	selected  int
	filter    string
	searching bool
	// back is the menu that Escape returns to.
	back *picker
	// cancel tells the server that the user left a pending request.
	cancel func()
	// provider limits an account menu. focus keeps a moved account selected.
	provider, focus string
	expanded        bool
	// rail selects a provider of a model menu.
	rail      int
	railFocus bool
	// decorate changes what the rows of a model menu do.
	decorate func(*picker)
	previous *modelMeta
}

// confirmation is a request that waits for an explicit yes.
type confirmation struct {
	prompt string
	accept func()
}

// visible returns the indexes of the items that match the search.
func (p *picker) visible() []int {
	if p.kind == pickerModels {
		return p.visibleModels()
	}
	filter := strings.ToLower(p.filter)
	var found []int
	for index, item := range p.items {
		if strings.Contains(strings.ToLower(item.label), filter) {
			found = append(found, index)
		}
	}
	return found
}

func (p *picker) move(delta int) {
	count := len(p.visible())
	switch {
	case count == 0:
		p.selected = 0
	case delta == 1 || delta == -1:
		p.selected = (p.selected + delta + count) % count
	default:
		p.selected = min(max(p.selected+delta, 0), count-1)
	}
}

func (p *picker) choice() (pickerChoice, bool) {
	visible := p.visible()
	if p.selected >= len(visible) {
		return pickerChoice{}, false
	}
	return p.items[visible[p.selected]], true
}

func (p *picker) insert(text string) {
	for _, c := range text {
		if !unicode.IsControl(c) && utf8.RuneCountInString(p.filter) < filterRuneLimit {
			p.filter += string(c)
			p.selected = 0
		}
	}
}

// openMenu sends a list request. The reply fills the menu unless the user left
// it before the reply arrived.
func (a *app) openMenu(command protocol.Command, build func(value map[string]jsontext.Value) (*picker, string)) error {
	waiting := &picker{kind: pickerWaiting, title: "Request pending"}
	if !a.request(command, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		if a.picker != waiting {
			return
		}
		a.picker = nil
		if failure != "" {
			a.note(failure)
			return
		}
		// A builder can open a panel instead and return no menu.
		menu, problem := build(value)
		if problem != "" {
			a.note(problem)
			return
		}
		a.picker = menu
	}) {
		return errRefused
	}
	a.picker = waiting
	return nil
}

func menuField(raw jsontext.Value) string {
	text := []rune(strings.TrimSpace(Sanitize(stringValue(raw))))
	return string(text[:min(len(text), menuFieldRunes)])
}

func firstOf(values ...string) string {
	for _, value := range values {
		if value != "" {
			return value
		}
	}
	return ""
}

func sessionMenu(value map[string]jsontext.Value, trash bool) (*picker, string) {
	values, ok := snapshotArray(value["sessions"])
	if !ok {
		return nil, "Invalid menu response."
	}
	menu := &picker{kind: pickerSessions, title: "Resume session · X trash (confirmation required)"}
	if trash {
		menu.kind, menu.title = pickerTrash, "Session trash · select to restore · kept for 7 days"
	}
	selected := -1
	for _, raw := range values[:min(len(values), sessionMenuLimit)] {
		item, ok := snapshotObject(raw)
		id := stringValue(item["id"])
		if !ok || id == "" {
			continue
		}
		label := fmt.Sprintf("%s · %s · %s · %d pages · %d msgs",
			firstOf(menuField(item["last_message_local"]), "unknown · no prompt yet"), menuField(item["id"]),
			firstOf(menuField(item["preview"]), menuField(item["label"]), menuField(item["id"])),
			snapshotUint(item["pages"]), snapshotUint(item["messages"]))
		if boolValue(item["current"]) {
			label += " · current"
		} else if selected < 0 {
			selected = len(menu.items)
		}
		var command protocol.Command = protocol.ResumeCommand{Session: id}
		if item["deleted_at"].Kind() == '0' {
			command = protocol.RestoreSessionCommand{Session: id}
		}
		menu.items = append(menu.items, pickerChoice{label: label, command: command})
	}
	if len(menu.items) == 0 {
		return nil, "No entries available."
	}
	menu.selected = max(selected, 0)
	return menu, ""
}

// treeMenu lists the branches and pages of a session. The rewind menu lists
// only the pages. The current branch or page only closes the menu.
func treeMenu(value map[string]jsontext.Value, rewind bool) (*picker, string) {
	current := stringValue(value["current"])
	menu := &picker{kind: pickerTree, title: "Session tree"}
	if rewind {
		menu.kind, menu.title = pickerRewind, "Rewind to page"
	}
	selected := -1
	add := func(label string, command protocol.Command) {
		if command == nil && selected < 0 {
			selected = len(menu.items)
		}
		menu.items = append(menu.items, pickerChoice{label: Sanitize(label), command: command})
	}
	marker := func(item map[string]jsontext.Value) string {
		if boolValue(item["current"]) {
			return "●"
		}
		return " "
	}
	if branches, ok := snapshotArray(value["branches"]); ok && !rewind {
		for _, raw := range branches {
			branch, _ := snapshotObject(raw)
			session := stringValue(branch["session"])
			label := fmt.Sprintf("%s %s · %s · %s · %dp · created %d", marker(branch),
				firstOf(stringValue(branch["label"]), session), session,
				firstOf(stringValue(branch["status"]), "saved"),
				snapshotUint(branch["pages"]), snapshotUint(branch["created"]))
			for _, key := range []string{"model", "preview"} {
				if text := stringValue(branch[key]); text != "" {
					label += " · " + text
				}
			}
			var command protocol.Command
			if !boolValue(branch["current"]) {
				command = protocol.ResumeCommand{Session: session}
			}
			add(label, command)
		}
	}
	pages, _ := snapshotArray(value["pages"])
	for _, raw := range pages {
		page, _ := snapshotObject(raw)
		number := snapshotUint(page["page"])
		label := fmt.Sprintf("%s Page %d · %s · prompt %d", marker(page), number,
			stringValue(page["preview"]), snapshotUint(page["prompt_id"]))
		for _, key := range []string{"favorite", "archived", "detached"} {
			if boolValue(page[key]) {
				label += " · " + key
			}
		}
		var command protocol.Command
		if !boolValue(page["current"]) && !boolValue(page["detached"]) {
			command = protocol.RewindSessionCommand{Session: current, Page: number}
		}
		add(label, command)
	}
	if len(menu.items) == 0 {
		return nil, "No session pages are available."
	}
	menu.selected = max(selected, 0)
	return menu, ""
}

// switchReply follows a request that replaces the visible session.
func (a *app) switchReply(source, label string) reply {
	return func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		a.noteReply(func(value map[string]jsontext.Value) {
			s := a.state
			a.historyRead = false
			s.Notes = nil
			s.CommandSource = source
			defer func() { s.CommandSource = "" }()
			s.CommandNote(label + ": " + stringValue(value["session"]))
			// The snapshot of the other session replaces the transcript.
			if err := s.AcceptResult(result, time.Now()); err != nil {
				a.noteError(err)
			}
		})(value, result, failure)
	}
}

// choose sends the request of the selected row and closes the menu.
func (a *app) choose() {
	choice, ok := a.picker.choice()
	if !ok {
		return
	}
	if choice.open != nil {
		choice.open()
		return
	}
	menuProvider := a.picker.provider
	a.picker = nil
	var handle reply
	switch choice.command.(type) {
	case nil:
		return
	case protocol.ResumeCommand:
		handle = a.switchReply("/resume", "Resumed session")
	case protocol.RewindSessionCommand:
		handle = a.switchReply("/rewind", "Rewound")
	case protocol.SelectModelCommand:
		handle = a.modelReply("")
	case protocol.GoalSelectCommand:
		handle = a.goalReply("/goal select", true)
	case protocol.SelectAccountCommand:
		command := choice.command.(protocol.SelectAccountCommand)
		if menuProvider != "" {
			// A provider menu stays open so that the new mark is visible.
			a.picker = a.accountMenu(menuProvider, choice.key)
		}
		handle = a.accountReply(menuProvider, choice.key, func(label string) string {
			return "Active account switched: " + command.Provider + label
		})
	case protocol.RestoreSessionCommand:
		handle = a.noteReply(func(value map[string]jsontext.Value) {
			a.note("Restored session " + stringValue(value["restored"]) + " to /resume.")
		})
	}
	a.request(choice.command, handle)
}

// trashSelected asks before it moves the selected saved session to the trash.
func (a *app) trashSelected() {
	menu := a.picker
	choice, ok := menu.choice()
	resume, saved := choice.command.(protocol.ResumeCommand)
	owner := a.state.Session()
	if !ok || !saved || owner == "" {
		return
	}
	target := resume.Session
	a.confirm = &confirmation{
		prompt: "Move session '" + target + "' to trash for 7 days?",
		accept: func() {
			a.request(protocol.DeleteSessionCommand{Session: owner, Target: &target}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
				// A reply from an earlier session must not edit this view.
				if a.state.Session() != owner {
					return
				}
				switch {
				case failure != "":
					a.note(failure)
				case stringValue(value["trashed"]) != target:
					a.note("Session deletion was not confirmed.")
				default:
					for index, item := range menu.items {
						if item.command != nil && item.command == choice.command {
							menu.items = append(menu.items[:index], menu.items[index+1:]...)
							break
						}
					}
					menu.move(0)
					a.note("Session " + target + " moved to trash for 7 days.")
				}
			})
		},
	}
}

// menuKey handles the keys of the confirmation and of the open menu.
func (a *app) menuKey(key Key) {
	cancel := key.Code == KeyEsc || key.Ctrl() && key.IsChar('c')
	plain := !key.Ctrl() && !key.Alt()
	if pending := a.confirm; pending != nil {
		switch {
		case key.Code == KeyEnter || plain && (key.IsChar('y') || key.IsChar('Y')):
			a.confirm = nil
			pending.accept()
		case cancel || plain && (key.IsChar('n') || key.IsChar('N')):
			a.confirm = nil
		}
		return
	}
	switch {
	case a.help != nil:
		a.helpKey(key)
		return
	case a.state.ProxyStatus != nil:
		a.proxyKey(key)
		return
	case a.ops != nil && a.picker == nil:
		a.opsKey(key)
		return
	case a.detail != nil:
		a.detailKey(key)
		return
	case a.tasksOpen() && a.login == nil && a.picker == nil:
		a.tasksKey(key)
		return
	}
	if a.login != nil {
		a.loginKey(key)
		return
	}
	if a.permissions != nil {
		if key.Ctrl() && key.IsChar('c') {
			key = Key{Code: KeyEsc}
		}
		a.permissionsKey(key)
		return
	}
	if a.picker == nil {
		if a.settings != nil {
			if key.Ctrl() && key.IsChar('c') {
				key = Key{Code: KeyEsc}
			}
			a.runSettings(a.settings.key(key))
		}
		return
	}
	p := a.picker
	if p.kind == pickerModelInput {
		a.modelInputKey(key)
		return
	}
	if p.kind == pickerModels && a.modelKey(key) {
		return
	}
	if !p.searching && (p.kind == pickerGoals && plain && a.goalKey(key) || p.kind == pickerAccounts && a.accountKey(key)) {
		return
	}
	switch {
	case cancel && p.searching:
		p.setSearch(false)
	case cancel:
		a.picker = p.back
		if p.cancel != nil {
			p.cancel()
		}
	case key.Code == KeyUp:
		p.move(-1)
	case key.Code == KeyDown:
		p.move(1)
	case key.Code == KeyPageUp:
		p.move(-6)
	case key.Code == KeyPageDown:
		p.move(6)
	case key.Code == KeyHome:
		p.move(-len(p.items))
	case key.Code == KeyEnd:
		p.move(len(p.items))
	case key.Code == KeyEnter:
		a.choose()
	case key.Code == KeyBackspace && p.searching:
		if _, size := utf8.DecodeLastRuneInString(p.filter); size > 0 {
			p.filter, p.selected = p.filter[:len(p.filter)-size], 0
		}
	case key.Code == KeyChar && plain && p.searching:
		p.insert(string(key.Rune))
	case plain && key.IsChar('/'):
		p.setSearch(true)
	case plain && p.kind == pickerSessions && (key.IsChar('x') || key.IsChar('X')):
		a.trashSelected()
	}
}

// menuRect is the area of the confirmation or the open menu.
func (a *app) menuRect(screen Rect) (Rect, bool) {
	switch {
	case a.confirm != nil:
		width := max(1, ModalWidthOf(screen.Width)-2)
		rows := 0
		for _, line := range textLines(Sanitize(a.confirm.prompt)) {
			rows += max(1, (utf8.RuneCountInString(line)+width-1)/width)
		}
		return ContentModalBelow(screen, max(rows, 1)+4, ModalReservedTop), true
	case a.login != nil:
		return Panel(screen, loginPanelRows), true
	case a.picker != nil:
		return PanelBelow(screen, menuPanelRows, ModalReservedTop), true
	case a.state.ProxyStatus != nil:
		return proxyRect(screen), true
	case a.permissions != nil:
		return permissionsRect(screen), true
	case a.settings != nil:
		return settingsRect(screen), true
	}
	return Rect{}, false
}

func (a *app) drawMenu(screen Rect, theme Theme) {
	rect, ok := a.menuRect(screen)
	if !ok {
		return
	}
	draw := func(area Rect, row int, text string, token Token) {
		if row >= 0 && row < area.Height {
			a.canvas.drawPatched(area.X, area.Y+row, area.Width, PlainViewLine(ellipsize(text, area.Width, theme.ASCII), theme.Style(token)))
		}
	}
	if a.confirm == nil && a.picker == nil {
		return
	}
	a.canvas.Screen.HideCursor()
	if a.confirm != nil {
		inner := drawPanel(a.canvas, rect, "Confirm", theme, TokenWarning)
		rows := WordWrapLine(PlainViewLine(Sanitize(a.confirm.prompt), theme.Style(TokenText)), max(1, inner.Width))
		for index, row := range rows[:min(len(rows), max(0, inner.Height-1))] {
			a.canvas.drawPatched(inner.X, inner.Y+index, inner.Width, row)
		}
		draw(inner, inner.Height-1, "Enter/y confirm · Esc/n cancel", TokenCyan)
		return
	}
	p := a.picker
	inner := drawPanel(a.canvas, rect, p.title, theme, TokenBorder)
	if inner.Width < 16 || inner.Height < 5 {
		draw(inner, 0, "Resize terminal. Esc back.", TokenText)
		return
	}
	body := inner.Height - 5
	if p.kind == pickerWaiting {
		draw(inner, 0, "Please wait…", TokenText)
		draw(inner, inner.Height-1, "Esc back", TokenMuted)
		return
	}
	if p.kind == pickerModelInput {
		a.drawModelInput(inner, theme)
		return
	}
	visible := p.visible()
	selected := min(p.selected, max(0, len(visible)-1))
	if p.kind != pickerModels {
		draw(inner, 0, fmt.Sprintf("%d/%d | %s", min(selected+1, len(visible)), len(visible), p.title), TokenCyan)
	}
	if len(visible) == 0 && p.kind != pickerModels {
		draw(inner, 1, "No matching entries", TokenText)
	}
	rows := max(1, body-1)
	if p.expanded && len(visible) > 0 {
		// The objective of the selected goal takes the lower part.
		rows = max(1, (body-1)*55/100)
		detail := "Objective: " + p.items[visible[selected]].detail
		for index, line := range textRows(detail, inner.Width, theme.Style(TokenMuted)) {
			if row := rows + 2 + index; row < body {
				a.canvas.drawPatched(inner.X, inner.Y+row, inner.Width, line)
			}
		}
	}
	start := max(0, selected-(rows-1))
	list := inner
	if p.kind == pickerProfiling && inner.Width >= 76 && len(visible) > 0 && p.items[visible[selected]].detail != "" {
		// The timings of the selected record take the right half.
		list.Width = inner.Width / 2
		for index, line := range textRows(p.items[visible[selected]].detail, inner.Width-list.Width, theme.Style(TokenMuted)) {
			if index < rows {
				a.canvas.drawPatched(inner.X+list.Width, inner.Y+1+index, inner.Width-list.Width, line)
			}
		}
	}
	if p.kind == pickerModels {
		a.drawModels(Rect{inner.X, inner.Y, inner.Width, body}, theme)
		rows = 0
	}
	for row := 0; row < rows && start+row < len(visible); row++ {
		label := p.items[visible[start+row]].label
		if start+row != selected {
			draw(list, row+1, "  "+label, TokenText)
			continue
		}
		text := ellipsize(theme.Marker()+" "+label, list.Width, theme.ASCII)
		a.canvas.drawPatched(inner.X, inner.Y+row+1, list.Width, PlainViewLine(text, theme.Selected()))
	}
	if len(a.state.Notes) > 0 && time.Now().Before(a.state.NoticeDeadline) {
		draw(inner, body, "[notice] "+a.state.Notes[len(a.state.Notes)-1], TokenText)
	}
	input := Rect{inner.X, inner.Y + inner.Height - 3, inner.Width, 1}
	a.canvas.drawPatched(input.X, input.Y, input.Width, PlainViewLine("Search: "+p.filter, theme.Selected()))
	if p.searching {
		a.canvas.Screen.ShowCursor(input.X+min(input.Width-1, 8+DisplayWidth(p.filter)), input.Y)
	}
	hint := "Esc back | Enter select | arrows | / search"
	if p.kind == pickerTree || p.kind == pickerRewind {
		hint = "Up/Down · Enter switch/resume · Esc close"
	}
	switch p.kind {
	case pickerModels:
		hint = "←/→ · ↑↓ · Enter select · / search · d delete · Esc back"
		if inner.Width >= 73 {
			hint = "←/→ providers · ↑↓ models · Enter select · / search · + add · d delete · Esc back"
		}
	case pickerAccounts:
		hint = "Enter switch · Alt+Up/Down reorder · X logout · Esc back"
	case pickerGoals:
		hint = "Enter select · Space expand · a save current · e edit · d delete · Esc back"
	}
	draw(inner, inner.Height-1, hint, TokenMuted)
}
