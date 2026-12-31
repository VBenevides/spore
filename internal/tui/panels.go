package tui

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const (
	opsRowLimit     = 1024
	opsVisibleLimit = 16
	detailLineLimit = 4000
	detailCellLimit = 8000
	jobRefreshEvery = time.Second
	taskPanelRows   = 28
)

type opsKind int

const (
	opsJobs opsKind = iota
	opsServices
	opsAgents
)

var (
	opsTitles = [...]string{"Jobs", "Services", "Agents"}
	opsEmpty  = [...]string{"No jobs recorded", "No services recorded", "No delegated agents recorded"}
)

// opsRow is one job, service or agent in the operations panel.
type opsRow struct {
	session, id, status string
	// text is the command of a job, or the task of an agent.
	text              string
	started, finished uint64
	service           bool
	exit              *int32
}

// opsPanel lists the jobs, services or agents of every session.
type opsPanel struct {
	kind     opsKind
	all      bool
	selected int
	rows     []opsRow
	// session filters the current tab. It is read when the panel opens.
	session string
	hits    map[int]int
	area    Rect
}

// detailView shows the output of a job or the record of an agent.
type detailView struct {
	row        opsRow
	job        bool
	output     string
	failure    string
	truncated  bool
	transcript []protocol.AgentMessage
	scroll     int
	bottom     int
	// follow keeps a running job at its newest output.
	follow  bool
	back    *opsPanel
	refresh time.Time
}

func (p *opsPanel) visible() []opsRow {
	if p.all {
		return p.rows
	}
	var rows []opsRow
	for _, row := range p.rows {
		if row.session == p.session {
			rows = append(rows, row)
		}
	}
	return rows
}

func (p *opsPanel) selectedRow() (opsRow, bool) {
	rows := p.visible()
	if p.selected >= len(rows) {
		return opsRow{}, false
	}
	return rows[p.selected], true
}

func (p *opsPanel) move(delta int) {
	p.selected = min(max(p.selected+delta, 0), max(0, len(p.visible())-1))
}

// order puts services first, then the newest rows, and keeps the selected row.
func (p *opsPanel) order() {
	chosen, had := p.selectedRow()
	slices.SortStableFunc(p.rows, func(a, b opsRow) int {
		rank := func(row opsRow) int {
			if row.service {
				return 0
			}
			return 1
		}
		return cmp.Or(rank(a)-rank(b), cmp.Compare(b.started, a.started), strings.Compare(a.id, b.id))
	})
	p.move(0)
	if !had {
		return
	}
	if index := slices.IndexFunc(p.visible(), func(row opsRow) bool { return row.session == chosen.session && row.id == chosen.id }); index >= 0 {
		p.selected = index
	}
}

func jobRow(entry protocol.JobEntry) opsRow {
	return opsRow{
		session: entry.SessionID, id: entry.ID, status: jobStatusName(entry.Status), text: entry.Command,
		started: entry.StartedAt, finished: entry.FinishedAt, service: entry.Kind == protocol.KindService, exit: entry.ExitCode,
	}
}

func jobStatusName(status protocol.JobStatus) string {
	name, err := status.MarshalText()
	if err != nil {
		return "unknown"
	}
	return strings.ReplaceAll(string(name), "_", " ")
}

func statusToken(row opsRow) Token {
	switch row.status {
	case "completed", "succeeded":
		return TokenEmerald
	case "failed", "timed out", "interrupted":
		return TokenError
	case "cancelled":
		return TokenDisabled
	}
	return TokenWarning
}

func parseOpsRows(value map[string]jsontext.Value, kind opsKind) ([]opsRow, bool) {
	key := "jobs"
	if kind == opsAgents {
		key = "agents"
	}
	items, ok := snapshotArray(value[key])
	if !ok {
		return nil, false
	}
	var rows []opsRow
	for _, raw := range items {
		if len(rows) == opsRowLimit {
			break
		}
		if kind == opsAgents {
			var agent protocol.AgentSummary
			if json.Unmarshal(raw, &agent) == nil {
				rows = append(rows, opsRow{session: agent.SessionID, id: agent.ID, status: agent.Status, text: agent.Task, started: agent.StartedAt, finished: agent.FinishedAt})
			}
			continue
		}
		var entry protocol.JobEntry
		if json.Unmarshal(raw, &entry) == nil && (entry.Kind == protocol.KindService) == (kind == opsServices) {
			rows = append(rows, jobRow(entry))
		}
	}
	return rows, true
}

// openPanel requests the rows of an operations panel.
func (a *app) openPanel(kind opsKind) error {
	var command protocol.Command = protocol.ListJobsCommand{}
	if kind == opsAgents {
		command = protocol.ListAgentsCommand{}
	}
	return a.openMenu(command, func(value map[string]jsontext.Value) (*picker, string) {
		rows, ok := parseOpsRows(value, kind)
		if !ok {
			return nil, "Invalid " + strings.ToLower(opsTitles[kind]) + " response."
		}
		a.ops = &opsPanel{kind: kind, rows: rows, session: a.state.Session()}
		a.ops.order()
		a.ops.selected = 0
		return nil, ""
	})
}

// openSelected reads the output of the selected job or the record of an agent.
func (a *app) openSelected() {
	panel := a.ops
	row, ok := panel.selectedRow()
	if !ok || a.panelPending {
		return
	}
	if panel.kind != opsAgents {
		a.readJob(row, panel)
		return
	}
	a.panelPending = true
	a.request(protocol.AgentDetailCommand{Session: row.session, Agent: row.id}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		a.panelPending = false
		var agent protocol.AgentSummary
		switch {
		case a.ops != panel:
		case failure != "":
			a.note(failure)
		case json.Unmarshal(value["agent"], &agent) != nil:
			a.note("Invalid agent detail response.")
		default:
			view := &detailView{
				row:    opsRow{id: agent.ID, status: agent.Status, text: agent.Task, started: agent.StartedAt, finished: agent.FinishedAt},
				output: agent.Output, truncated: agent.OutputTruncated, back: panel,
			}
			if agent.Error != nil {
				view.failure = *agent.Error
			}
			_ = json.Unmarshal(value["transcript"], &view.transcript)
			a.ops, a.detail = nil, view
		}
	})
}

// readJob reads the output of a job. A refresh of the open view keeps its
// panel and scroll position.
func (a *app) readJob(row opsRow, panel *opsPanel) {
	a.panelPending = true
	open := a.detail
	a.request(protocol.JobOutputCommand{Session: row.session, ID: row.id}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		a.panelPending = false
		// The user can leave before the reply arrives.
		if a.detail != open || open == nil && a.ops != panel {
			return
		}
		if failure != "" {
			a.note(failure)
			return
		}
		view := &detailView{job: true, back: panel, follow: true}
		if open != nil {
			view.scroll, view.follow, view.bottom = open.scroll, open.follow, open.bottom
		}
		job, _ := snapshotObject(value["job"])
		var status protocol.JobStatus
		if json.Unmarshal(job["status"], &status) == nil {
			row.status = jobStatusName(status)
		}
		if job["finished_at"].Kind() == '0' {
			row.finished = snapshotUint(job["finished_at"])
		}
		output, _ := snapshotObject(value["output"])
		stdout, stderr := stringValue(output["stdout"]), stringValue(output["stderr"])
		running := row.status == "running"
		switch {
		case stdout == "" && running:
			stdout = "Running. No output yet."
		case stdout == "" && stderr == "" && stringValue(value["error"]) == "":
			stdout = "(no output)"
		}
		view.row, view.output, view.truncated = row, stdout, boolValue(output["truncated"])
		view.failure = strings.TrimPrefix(stderr+"\n"+stringValue(value["error"]), "\n")
		view.failure = strings.TrimSuffix(view.failure, "\n")
		view.follow = running && view.follow
		if running {
			view.refresh = time.Now().Add(jobRefreshEvery)
		}
		a.ops, a.detail = nil, view
	})
}

// refreshDetail reads the output of the open running job again.
func (a *app) refreshDetail(now time.Time) {
	view := a.detail
	if view == nil || !view.job || view.refresh.IsZero() || now.Before(view.refresh) || a.panelPending {
		return
	}
	view.refresh = time.Time{}
	a.readJob(view.row, view.back)
}

func (a *app) cancelSelectedJob() {
	panel := a.ops
	row, ok := panel.selectedRow()
	if !ok || panel.kind == opsAgents || row.status != "running" || row.session != panel.session {
		return
	}
	a.request(protocol.JobCancelCommand{Session: row.session, ID: row.id}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		if failure != "" {
			a.note(failure)
			return
		}
		job, _ := snapshotObject(value["job"])
		a.note("Job " + firstOf(stringValue(job["id"]), "job") + " cancel requested by the user. It must not retry on its own.")
	})
}

// observePanels updates an open panel from a server event.
func (a *app) observePanels(event protocol.Event) {
	panel := a.ops
	if panel == nil {
		return
	}
	now := uint64(time.Now().Unix())
	switch kind := event.Kind.(type) {
	case protocol.JobCompletedEvent:
		if panel.kind == opsAgents {
			return
		}
		for index, row := range panel.rows {
			if row.session != kind.Job.SessionID || row.id != kind.Job.ID {
				continue
			}
			row.status, row.finished = jobStatusName(kind.Job.Status), 0
			if kind.Job.Status != protocol.JobRunning {
				row.finished = max(now, row.started)
			}
			panel.rows[index] = row
			panel.order()
			return
		}
	case protocol.StateEvent:
		if panel.kind != opsAgents {
			return
		}
		session := a.state.Session()
		for _, agent := range a.state.Agents {
			index := slices.IndexFunc(panel.rows, func(row opsRow) bool { return row.session == session && row.id == agent.ID })
			if index < 0 {
				index = len(panel.rows)
				panel.rows = append(panel.rows, opsRow{session: session, id: agent.ID, started: agent.Started})
			}
			row := &panel.rows[index]
			row.status, row.text = agent.Status, agent.Task
			terminal := agent.Status == "completed" || agent.Status == "failed" || agent.Status == "cancelled"
			if terminal && row.finished == 0 {
				row.finished = max(now, row.started)
			}
		}
		panel.order()
	}
}

func (a *app) opsKey(key Key) {
	panel := a.ops
	switch {
	case key.Code == KeyEsc || key.Ctrl() && key.IsChar('c'):
		a.ops = nil
	case key.Code == KeyTab || key.Code == KeyRight || key.Code == KeyBackTab || key.Code == KeyLeft:
		panel.all, panel.selected = !panel.all, 0
	case key.Code == KeyUp:
		panel.move(-1)
	case key.Code == KeyDown:
		panel.move(1)
	case key.Code == KeyPageUp:
		panel.move(-10)
	case key.Code == KeyPageDown:
		panel.move(10)
	case key.Code == KeyHome:
		panel.move(-len(panel.rows))
	case key.Code == KeyEnd:
		panel.move(len(panel.rows))
	case key.Code == KeyEnter:
		a.openSelected()
	case key.IsChar('d') && !key.Ctrl() && !key.Alt():
		a.cancelSelectedJob()
	}
}

func (a *app) detailKey(key Key) {
	switch {
	case key.Code == KeyEsc || key.Ctrl() && (key.IsChar('b') || key.IsChar('c')):
		// A job returns to its list. An agent record closes the panel.
		if a.detail.job {
			a.ops = a.detail.back
		}
		a.detail = nil
	case key.Code == KeyUp:
		a.detail.move(-1)
	case key.Code == KeyDown:
		a.detail.move(1)
	case key.Code == KeyPageUp:
		a.detail.move(-10)
	case key.Code == KeyPageDown:
		a.detail.move(10)
	case key.Code == KeyHome:
		a.detail.move(-1 << 30)
	case key.Code == KeyEnd:
		a.detail.move(1 << 30)
	}
}

// move scrolls the view. A running job follows again at the end.
func (v *detailView) move(delta int) {
	base := v.scroll
	if v.follow {
		base = v.bottom
	}
	v.scroll = min(max(base+delta, 0), v.bottom)
	v.follow = v.job && v.row.status == "running" && v.scroll >= v.bottom
}

func opsElapsed(started, finished, now uint64) string {
	end := now
	if finished > started {
		end = finished
	}
	seconds := end - min(started, end)
	switch {
	case seconds < 60:
		return strconv.FormatUint(seconds, 10) + "s"
	case seconds < 3600:
		return strconv.FormatUint(seconds/60, 10) + "m"
	}
	return strconv.FormatUint(seconds/3600, 10) + "h"
}

func opsLine(row opsRow, kind opsKind, now uint64, ascii bool) string {
	elapsed := opsElapsed(row.started, row.finished, now)
	if kind == opsAgents {
		return fmt.Sprintf("%-11s %5s  %s · %s · %s", Sanitize(row.status), elapsed, Sanitize(row.id), Sanitize(row.session), Sanitize(row.text))
	}
	glyph, suffix := "", ""
	if row.service {
		glyph, suffix = SpinnerStopped+" ", " · service"
		if row.status == "running" {
			glyph = SpinnerWallGlyph(ascii) + " "
		}
	}
	if row.exit != nil && row.status != "running" {
		suffix += fmt.Sprintf(" · exit %d", *row.exit)
	}
	return fmt.Sprintf("%s%-11s %5s  %s · %s%s", glyph, row.status, elapsed, Sanitize(row.id), Sanitize(row.text), suffix)
}

func (a *app) drawOps(screen Rect, theme Theme) {
	panel := a.ops
	rows := panel.visible()
	rect := ContentModalBelow(screen, min(max(len(rows), 1), opsVisibleLimit)+6, ModalReservedTop)
	a.canvas.Screen.HideCursor()
	inner := drawPanel(a.canvas, rect, opsTitles[panel.kind], theme, TokenCyan)
	line := func(row int, text string, style tcell.Style) {
		if row >= 0 && row < inner.Height {
			a.canvas.drawPatched(inner.X, inner.Y+row, inner.Width, PlainViewLine(ellipsize(text, inner.Width, theme.ASCII), style))
		}
	}
	panel.hits, panel.area = map[int]int{}, inner
	if inner.Width < 16 || inner.Height < 5 {
		line(0, "Resize terminal. Esc closes.", theme.Style(TokenText))
		return
	}
	muted := theme.Style(TokenMuted)
	current := 0
	for _, row := range panel.rows {
		if row.session == panel.session {
			current++
		}
	}
	first, second := theme.Accent(), muted
	if panel.all {
		first, second = muted, theme.Accent()
	}
	a.canvas.drawPatched(inner.X, inner.Y, inner.Width, ViewLine{
		{fmt.Sprintf("Current Session (%d)", current), first}, {" · ", muted},
		{fmt.Sprintf("All Sessions (%d)", len(panel.rows)), second},
	})
	header, hint := "ID · COMMAND", "Tab/←→ switch · ↑↓ select · Enter output · d cancel · Esc close"
	if panel.kind == opsAgents {
		header, hint = "ID · SESSION · TASK", "Tab/←→ switch · ↑↓ select · Enter open · Esc close"
	}
	line(1, fmt.Sprintf("  %-11s %5s  %s", "STATUS", "ELAPSED", header), muted)
	capacity := max(1, inner.Height-3)
	start := max(0, panel.selected-(capacity-1))
	now := uint64(time.Now().Unix())
	for offset := 0; offset < capacity && start+offset < len(rows); offset++ {
		row, chosen := rows[start+offset], start+offset == panel.selected
		marker, style := " ", theme.Style(statusToken(row))
		if chosen {
			marker = theme.Marker()
			// A running row keeps its warning color when selected.
			if statusToken(row) == TokenWarning {
				style = style.Background(theme.Color(TokenSelectedBg)).Bold(true)
			} else {
				style = theme.Selected()
			}
		}
		line(2+offset, marker+" "+opsLine(row, panel.kind, now, theme.ASCII), style)
		panel.hits[inner.Y+2+offset] = start + offset
	}
	if len(rows) == 0 {
		line(2, opsEmpty[panel.kind], muted)
	}
	line(inner.Height-1, hint, muted)
}

// textRows wraps sanitized text for a detail or task view.
func textRows(text string, width int, style tcell.Style) []ViewLine {
	var rows []ViewLine
	for index, line := range textLines(Sanitize(text)) {
		if index == detailLineLimit {
			break
		}
		if runes := []rune(line); len(runes) > detailCellLimit {
			line = string(runes[:detailCellLimit])
		}
		rows = append(rows, WordWrapLine(PlainViewLine(line, style), max(1, width))...)
	}
	return rows
}

func (v *detailView) rows(width int, theme Theme, now uint64) []ViewLine {
	label := "[SUB-AGENT]"
	if v.job {
		label = "[JOB]"
	}
	rows := textRows(fmt.Sprintf("%s %s · %s · %s", label, v.row.id, v.row.status, opsElapsed(v.row.started, v.row.finished, now)), width, theme.Accent())
	add := func(text string, token Token) {
		if text != "" {
			rows = append(rows, textRows(text, width, theme.Style(token))...)
		}
	}
	truncated := func() {
		if v.truncated {
			add("(output truncated)", TokenMuted)
		}
	}
	add(v.row.text, TokenTextBright)
	switch {
	case v.job:
		truncated()
		add(v.output, TokenText)
		if v.failure != "" {
			add("stderr", TokenCyan)
			add(v.failure, TokenError)
		}
	case v.failure != "":
		add(v.failure, TokenError)
	default:
		truncated()
		add(v.output, TokenMuted)
	}
	if len(v.transcript) > 0 {
		add("Transcript", TokenCyan)
		for _, message := range v.transcript[:min(len(v.transcript), 256)] {
			role, labelToken, body := message.Role, TokenCyan, TokenText
			if message.Tool != nil {
				role += " · " + *message.Tool
			}
			if message.IsError {
				labelToken, body = TokenError, TokenError
			}
			add(role, labelToken)
			add(message.Text, body)
		}
	}
	return rows
}

// drawScrolled draws rows from an offset and returns the largest offset.
func (a *app) drawScrolled(area Rect, rows []ViewLine, offset int) int {
	bottom := max(0, len(rows)-area.Height)
	offset = min(max(offset, 0), bottom)
	for index := 0; index < area.Height && offset+index < len(rows); index++ {
		a.canvas.drawPatched(area.X, area.Y+index, area.Width, rows[offset+index])
	}
	return bottom
}

func (a *app) drawDetail(screen Rect, theme Theme) {
	view := a.detail
	now := uint64(time.Now().Unix())
	width := max(1, ModalWidthOf(screen.Width)-2)
	rows := view.rows(width, theme, now)
	title := "Agent detail"
	if view.job {
		title = "Job output"
	}
	a.canvas.Screen.HideCursor()
	body := drawPanel(a.canvas, ContentModal(screen, len(rows)), title, theme, TokenCyan)
	view.bottom = max(0, len(rows)-body.Height)
	if view.follow {
		view.scroll = view.bottom
	}
	a.drawScrolled(body, rows, view.scroll)
}

// drawTasks draws the task board of the session.
func (a *app) drawTasks(screen Rect, theme Theme) {
	board := a.state.Tasks
	width, height := ModalWidthOf(screen.Width), min(max(0, screen.Height-2), taskPanelRows)
	rect := Rect{screen.X + (screen.Width-width)/2, screen.Y + (screen.Height-height)/2, width, height}
	a.canvas.Screen.HideCursor()
	inner := drawPanel(a.canvas, rect, "Tasks - saved session metadata", theme, TokenCyan)
	if inner.Height < 3 {
		return
	}
	var rows []ViewLine
	markers := [...]string{"[ ]", "[>]", "[x]", "[-]"}
	for _, phase := range board.Phases {
		rows = append(rows, textRows(phase.Name, inner.Width, theme.Style(TokenCyan))...)
		for _, task := range phase.Tasks {
			rows = append(rows, textRows(markers[task.Status]+" "+task.Title, inner.Width, theme.Style(TokenText))...)
			if task.Evidence != nil {
				rows = append(rows, textRows("  "+*task.Evidence, inner.Width, theme.Style(TokenMuted))...)
			}
		}
	}
	if len(rows) == 0 {
		rows = textRows("No tasks recorded", inner.Width, theme.Style(TokenText))
	}
	body := Rect{inner.X, inner.Y, inner.Width, inner.Height - 2}
	a.taskScroll = min(a.taskScroll, a.drawScrolled(body, rows, a.taskScroll))
	for index, text := range []string{fmt.Sprintf("Revision %d | Up/Down: scroll", board.Revision), "Esc or Ctrl+T: close"} {
		a.canvas.drawPatched(inner.X, body.Y+body.Height+index, inner.Width, PlainViewLine(text, theme.Style(TokenMuted)))
	}
}

func (a *app) tasksOpen() bool { return a.state.ShowTasks && a.state.Tasks != nil }

func (a *app) tasksKey(key Key) {
	switch {
	case key.Code == KeyEsc || key.Ctrl() && (key.IsChar('t') || key.IsChar('c')):
		a.state.ShowTasks = false
	case key.Code == KeyUp:
		a.taskScroll = max(0, a.taskScroll-1)
	case key.Code == KeyDown:
		a.taskScroll++
	}
}
