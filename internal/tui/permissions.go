package tui

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

// The File Permissions menu edits the path and command lists of the server.

type permissionList struct{ name, title, tab string }

// permissionLists are in screen order.
var permissionLists = []permissionList{
	{"deny_read", "Blocked paths (deny_read)", "Blocked"},
	{"deny_write", "Read-only paths (deny_write)", "Read-only"},
	{"allow_exceptions", "Allowed exceptions (allow_exceptions)", "Exceptions"},
	{"writable_roots", "Extra writable roots (writable_roots)", "Writable"},
	{"bash_allow", "Allowed commands (bash_allow)", "Allow"},
	{"bash_deny", "Denied commands (bash_deny)", "Deny"},
	{"protected_paths", "Protected paths (protected_paths)", "Protect"},
}

type permissionPromptKind int

const (
	promptNone permissionPromptKind = iota
	promptInput
	promptDelete
	promptWiden
)

// permissionPrompt is what the menu waits for.
type permissionPrompt struct {
	kind   permissionPromptKind
	list   string
	action string
	index  *uint
	text   string
	// problem tells why the last submit was refused. The input stays open.
	problem string
}

type permissionsMenu struct {
	rows      [][]string
	revision  *uint64
	list, row int
	prompt    permissionPrompt
	message   string
	file      string
	warning   string
	backend   string
	// conflicts is server evidence, with the path rules of the host.
	conflicts []map[string]jsontext.Value

	tabHits, rowHits []hit
}

// load reads a "permissions" result and keeps the selection.
func (m *permissionsMenu) load(value jsontext.Value) {
	object, ok := snapshotObject(value)
	if !ok {
		return
	}
	m.rows = make([][]string, len(permissionLists))
	for index, list := range permissionLists {
		for _, item := range jsonArray(object[list.name]) {
			if item.Kind() == '"' {
				m.rows[index] = append(m.rows[index], stringValue(item))
			}
		}
	}
	m.revision = nil
	if object["revision"].Kind() == '0' {
		revision := snapshotUint(object["revision"])
		m.revision = &revision
	}
	m.conflicts = nil
	for _, item := range jsonArray(object["conflicts"]) {
		if conflict, ok := snapshotObject(item); ok {
			m.conflicts = append(m.conflicts, conflict)
		}
	}
	m.file = firstOf(stringValue(object["file"]), m.file)
	m.warning = stringValue(object["notice"])
	m.backend = firstOf(stringValue(object["backend"]), "bubblewrap")
	m.clamp()
}

func (m *permissionsMenu) clamp() {
	m.row = min(max(m.row, 0), max(0, len(m.rows[m.list])-1))
}

func (m *permissionsMenu) setList(list int) {
	m.list = (list + len(permissionLists)) % len(permissionLists)
	m.row = 0
}

// conflict finds the overlap of one row. A blocking overlap comes first, and a
// loss comes before a win.
func (m *permissionsMenu) conflict(list, index int, blockingOnly bool) (winner bool, message string, found bool) {
	for _, kind := range []string{"blocking", "partial", "possible"} {
		if blockingOnly && kind != "blocking" {
			continue
		}
		for _, winner := range []bool{false, true} {
			prefix := "shadowed"
			if winner {
				prefix = "winner"
			}
			for _, conflict := range m.conflicts {
				at := conflict[prefix+"_index"]
				if firstOf(stringValue(conflict["kind"]), "blocking") == kind &&
					stringValue(conflict[prefix+"_list"]) == permissionLists[list].name &&
					at.Kind() == '0' && snapshotUint(at) == uint64(index) {
					return winner, firstOf(stringValue(conflict["message"]), "conflicting access rules"), true
				}
			}
		}
	}
	return false, "", false
}

func (m *permissionsMenu) listConflicts(list int) bool {
	for index := range m.rows[list] {
		if _, _, found := m.conflict(list, index, true); found {
			return true
		}
	}
	return false
}

// restriction tells why a list does not apply.
func (m *permissionsMenu) restriction() string {
	if permissionLists[m.list].name != "writable_roots" || m.backend == "bubblewrap" {
		return ""
	}
	return "the " + m.backend + " backend has no mount; the guard rules still apply, so a write there depends on the approval policy"
}

// widensAccess is true for a change that gives the agent more access.
func widensAccess(list, action string) bool {
	switch list {
	case "writable_roots":
		return action == "add" || action == "update"
	case "bash_allow":
		return action == "add" || action == "update" || action == "reset"
	case "deny_read", "deny_write":
		return action == "delete"
	case "bash_deny", "protected_paths":
		return action == "update" || action == "delete" || action == "reset"
	}
	return false
}

func (m *permissionsMenu) command(list, action string, index *uint, value string) *protocol.PermissionEditCommand {
	return &protocol.PermissionEditCommand{Revision: m.revision, List: list, Action: action, Index: index, Value: optionalText(value)}
}

func optionalText(value string) *string {
	if value == "" {
		return nil
	}
	return &value
}

func (m *permissionsMenu) submitInput() *protocol.PermissionEditCommand {
	text := strings.TrimSpace(m.prompt.text)
	if text == "" {
		m.prompt.problem = "the row is empty; type a path or pattern"
		return nil
	}
	for position, row := range m.rows[m.list] {
		if row == text && (m.prompt.index == nil || *m.prompt.index != uint(position)) {
			m.prompt.problem = "duplicate row: it already exists in this list"
			return nil
		}
	}
	list, index, action := m.prompt.list, m.prompt.index, "add"
	if index != nil {
		action = "update"
	}
	if widensAccess(list, action) {
		m.prompt = permissionPrompt{kind: promptWiden, list: list, action: action, index: index, text: text}
		return nil
	}
	m.prompt = permissionPrompt{}
	return m.command(list, action, index, text)
}

// enter confirms the open prompt.
func (m *permissionsMenu) enter() *protocol.PermissionEditCommand {
	prompt := m.prompt
	switch prompt.kind {
	case promptInput:
		return m.submitInput()
	case promptDelete:
		if widensAccess(prompt.list, "delete") {
			m.prompt.kind, m.prompt.action = promptWiden, "delete"
			return nil
		}
		m.prompt = permissionPrompt{}
		return m.command(prompt.list, "delete", prompt.index, "")
	case promptWiden:
		m.prompt = permissionPrompt{}
		value := prompt.text
		if prompt.action != "add" && prompt.action != "update" {
			value = ""
		}
		return m.command(prompt.list, prompt.action, prompt.index, value)
	}
	return nil
}

// reset restores the path lists. A guard list resets alone, after a confirmation.
func (m *permissionsMenu) reset() *protocol.PermissionEditCommand {
	list := permissionLists[m.list].name
	if widensAccess(list, "reset") {
		m.prompt = permissionPrompt{kind: promptWiden, list: list, action: "reset", text: "Reset of " + list}
		return nil
	}
	return &protocol.PermissionEditCommand{List: "deny_read", Action: "reset"}
}

// completePath completes the input with the one directory that matches.
func (m *permissionsMenu) completePath() {
	text := m.prompt.text
	slash := strings.LastIndexByte(text, '/')
	directory, prefix := firstOf(text[:slash+1], "."), text[slash+1:]
	entries, err := os.ReadDir(filepath.Clean(directory))
	if err != nil {
		return
	}
	var matches []string
	for _, entry := range entries {
		if entry.IsDir() && strings.HasPrefix(entry.Name(), prefix) {
			matches = append(matches, entry.Name())
		}
	}
	if len(matches) == 1 {
		m.prompt.text, m.prompt.problem = text[:slash+1]+matches[0]+"/", ""
	}
}

func (m *permissionsMenu) paste(text string) {
	if m.prompt.kind != promptInput {
		return
	}
	m.prompt.problem = ""
	m.prompt.text += strings.Map(func(c rune) rune {
		if unicode.IsControl(c) {
			return -1
		}
		return c
	}, text)
}

// key handles one key. It returns a change to save and whether to close.
func (m *permissionsMenu) key(key Key) (*protocol.PermissionEditCommand, bool) {
	open := m.prompt.kind != promptNone
	switch {
	case key.Code == KeyEsc:
		if !open {
			return nil, true
		}
		m.prompt, m.message = permissionPrompt{}, ""
	case key.Code == KeyEnter:
		return m.enter(), false
	case m.prompt.kind == promptInput:
		switch {
		case key.Code == KeyTab:
			m.completePath()
		case key.Code == KeyBackspace:
			if m.prompt.text != "" {
				m.prompt.text, m.prompt.problem = dropLastRune(m.prompt.text), ""
			}
		case filterRune(key):
			m.prompt.text, m.prompt.problem = m.prompt.text+string(key.Rune), ""
		}
	case open:
	case key.Code == KeyTab || key.Code == KeyRight:
		m.setList(m.list + 1)
	case key.Code == KeyBackTab || key.Code == KeyLeft:
		m.setList(m.list - 1)
	case key.Code == KeyUp:
		m.row--
		m.clamp()
	case key.Code == KeyDown:
		m.row++
		m.clamp()
	case key.IsChar('a'):
		m.message = ""
		m.prompt = permissionPrompt{kind: promptInput, list: permissionLists[m.list].name}
	case key.IsChar('e') || key.IsChar('d'):
		if len(m.rows[m.list]) == 0 {
			m.message = "there is no row; press a to add one"
			break
		}
		m.message = ""
		index := uint(m.row)
		m.prompt = permissionPrompt{kind: promptInput, list: permissionLists[m.list].name, index: &index, text: m.rows[m.list][m.row]}
		if key.IsChar('d') {
			m.prompt.kind = promptDelete
		}
	case key.IsChar('r'):
		return m.reset(), false
	}
	return nil, false
}

func (m *permissionsMenu) title() string {
	switch p := m.prompt; p.kind {
	case promptInput:
		if p.index != nil {
			return "Edit " + p.list + ": " + Sanitize(p.text) + "_"
		}
		return "Add to " + p.list + ": " + Sanitize(p.text) + "_"
	case promptDelete:
		return "Delete " + Sanitize(p.text) + "? Enter confirms, Esc keeps it"
	case promptWiden:
		return Sanitize(p.text) + " widens access. Enter confirms, Esc keeps it"
	}
	return "File Permissions"
}

func (m *permissionsMenu) hints() string {
	switch m.prompt.kind {
	case promptInput:
		return "Enter save · Esc cancel · Tab complete"
	case promptDelete:
		return "Enter delete · Esc keep"
	case promptWiden:
		return "Enter confirm · Esc keep"
	}
	return "Tab/←/→ list · ↑↓ move · a add · e edit · d delete · r reset · Esc back"
}

// openPermissions reads the lists and shows one of them.
func (a *app) openPermissions(list string) {
	settings := a.settings
	a.request(protocol.PermissionListCommand{}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		menu := &permissionsMenu{list: max(0, slices.IndexFunc(permissionLists, func(l permissionList) bool { return l.name == list }))}
		menu.load(value["permissions"])
		switch {
		case a.settings != settings:
		case failure != "" || menu.rows == nil:
			if settings != nil {
				settings.message = firstOf(failure, "Invalid permission response.")
			}
		default:
			a.permissions = menu
		}
	})
}

func (a *app) permissionsKey(key Key) {
	menu := a.permissions
	command, done := menu.key(key)
	if done {
		a.permissions = nil
	}
	if command == nil {
		return
	}
	a.request(*command, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		if failure != "" {
			menu.message = failure
			return
		}
		menu.load(value["permissions"])
		object, _ := snapshotObject(value["permissions"])
		menu.message = "saved; no restart is pending"
		if object["restart_pending"].Kind() == 't' {
			menu.message = "saved; Spore will restart automatically when the interaction and jobs finish"
		}
		a.reloadSettings(false)
	})
}

func permissionsRect(screen Rect) Rect { return PanelBelow(screen, menuPanelRows, ModalReservedTop) }

func (a *app) drawPermissions(screen Rect, theme Theme) {
	m := a.permissions
	m.tabHits, m.rowHits = nil, nil
	a.canvas.Screen.HideCursor()
	border := TokenCyan
	if m.prompt.kind == promptWiden || m.prompt.kind == promptDelete {
		border = TokenWarning
	}
	p := pane{a.canvas, drawPanel(a.canvas, permissionsRect(screen), "File Permissions", theme, border), theme.ASCII}
	muted := theme.Style(TokenMuted)
	if p.area.Width < 16 || p.area.Height < 6 {
		p.text(0, "Resize terminal. Esc cancels.", muted)
		return
	}
	foreground, _, _ := theme.Style(TokenError).Decompose()
	colored := foreground != tcell.ColorDefault
	alarm := func(color tcell.Color) tcell.Style {
		return tcell.StyleDefault.Background(color).Foreground(tcell.ColorBlack)
	}
	var tabs ViewLine
	x := p.area.X
	for index, list := range permissionLists {
		label, style := " "+list.tab+" ", muted
		if index == m.list {
			label, style = "["+list.tab+"]", theme.Selected()
			if m.prompt.kind != promptNone {
				style = theme.Accent()
			}
		}
		if colored && m.listConflicts(index) {
			style = alarm(tcell.ColorRed)
		}
		if available := p.area.X + p.area.Width - x; available > 0 {
			m.tabHits = append(m.tabHits, hit{index, Rect{x, p.area.Y, min(DisplayWidth(label), available), 1}})
		}
		tabs = append(tabs, ViewSpan{label, style})
		x += DisplayWidth(label)
		if index+1 < len(permissionLists) {
			tabs = append(tabs, ViewSpan{"│", muted})
			x++
		}
	}
	p.line(0, tabs)
	p.text(1, m.title(), theme.Accent())
	note := firstOf(m.prompt.problem, m.message, m.warning, m.file)
	p.text(p.area.Height-2, Sanitize(note), theme.Style(TokenWarning))
	p.text(p.area.Height-1, m.hints(), muted)

	body := p.sub(2, p.area.Height-4)
	rows := m.rows[m.list]
	line := 0
	if reason := m.restriction(); reason != "" {
		body.text(line, "  not used here: "+Sanitize(reason), muted)
		line++
	}
	if len(rows) == 0 {
		body.text(line, "  (no rows) — press a to add one to "+permissionLists[m.list].name, muted)
		return
	}
	for index := max(0, m.row-(body.area.Height-line-1)); index < len(rows) && line < body.area.Height; index++ {
		marker, style := "  ", theme.Style(TokenText)
		if index == m.row {
			marker, style = theme.Marker()+" ", theme.Selected()
		}
		label := marker + rows[index]
		if _, message, found := m.conflict(m.list, index, false); found {
			label += " — " + message
		}
		if winner, _, found := m.conflict(m.list, index, true); found && colored {
			style = alarm(tcell.ColorIndianRed)
			if winner {
				style = alarm(tcell.ColorYellow)
			}
		}
		body.text(line, Sanitize(label), style)
		m.rowHits = append(m.rowHits, hit{index, body.rowRect(line)})
		line++
	}
}

func (a *app) permissionsMouse(x, y, delta int, click bool) {
	m := a.permissions
	if m.prompt.kind != promptNone {
		return
	}
	if delta != 0 {
		m.row += delta / 3
		m.clamp()
		return
	}
	if !click {
		return
	}
	if target, ok := hitAt(m.tabHits, x, y); ok {
		m.setList(target.index)
	} else if target, ok := hitAt(m.rowHits, x, y); ok {
		m.row = target.index
	}
}
