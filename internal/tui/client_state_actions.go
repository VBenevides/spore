package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"path/filepath"
	"strings"
	"time"
)

const (
	MaxCommandNoteChars  = 512
	MaxDetachedFileBytes = 256 * 1024
	DetachedFileVersion  = 1
	DetachedFileName     = "detached-pages.json"
	MaxSkills            = 128
	MaxSkillName         = 64
	MaxSkillDescription  = 256
)

type QueuedPrompt struct {
	Text        string
	Attachments []string
}

func NewQueuedPrompt(text string, attachments []string) QueuedPrompt {
	return QueuedPrompt{Text: text, Attachments: append([]string(nil), attachments...)}
}

// AgentRow is the sanitized display metadata of one sub-agent.
type AgentRow struct {
	ID      string
	Task    string
	Status  string
	Started uint64
	Output  string
	Error   *string
}

type CellPoint struct{ Column, Row int }
type ScreenSelection struct{ Start, End CellPoint }
type TranscriptPoint struct{ Column, Row int }
type TranscriptSelection struct{ Start, End TranscriptPoint }

func parseAgents(snapshot map[string]jsontext.Value) []AgentRow {
	delegation, ok := snapshotObject(snapshot["delegation"])
	if !ok {
		return nil
	}
	agents, ok := snapshotArray(delegation["agents"])
	if !ok {
		return nil
	}
	var rows []AgentRow
	for _, raw := range agents {
		agent, ok := snapshotObject(raw)
		if !ok {
			continue
		}
		id, _ := snapshotString(agent["id"])
		task, _ := snapshotString(agent["task"])
		status, _ := snapshotString(agent["status"])
		started, _ := snapshotUintValue(agent["started"])
		output, _ := snapshotString(agent["output"])
		var failure *string
		if message, ok := snapshotString(agent["error"]); ok {
			copy := message
			failure = &copy
		}
		rows = append(rows, AgentRow{ID: id, Task: task, Status: status, Started: started, Output: output, Error: failure})
	}
	return rows
}

func (s *ClientState) automaticGoalTurn() bool {
	if s.Busy {
		return false
	}
	goal, ok := snapshotObject(s.Goal)
	if !ok {
		return false
	}
	status, _ := snapshotString(goal["status"])
	return status == "active"
}

// SessionImagesDir returns the private image directory of the session.
func (s *ClientState) SessionImagesDir() (string, bool) {
	directory, ok := snapshotString(s.Snapshot["state_dir"])
	if !ok || directory == "" || strings.ContainsRune(directory, '\x00') {
		return "", false
	}
	session, ok := snapshotString(s.Snapshot["session"])
	if !ok || !validSessionID(session) {
		return "", false
	}
	return filepath.Join(directory, "sessions", session, "images"), true
}

func (s *ClientState) detachedPagesPath(snapshot map[string]jsontext.Value) string {
	directory, ok := snapshotString(snapshot["state_dir"])
	if !ok || directory == "" || strings.ContainsRune(directory, '\x00') {
		return ""
	}
	session, ok := snapshotString(snapshot["session"])
	if !ok || !validSessionID(session) {
		return ""
	}
	return filepath.Join(directory, "sessions", session, DetachedFileName)
}

// LoadDetachedPages restores the session registry. Unsafe or corrupt entries
// are skipped without discarding valid neighbors.
func (s *ClientState) LoadDetachedPages(snapshot map[string]jsontext.Value) {
	s.pager().DetachedPages = nil
	path := s.detachedPagesPath(snapshot)
	if path == "" {
		return
	}
	data, exists, err := ReadPrivateBytes(path, MaxDetachedFileBytes)
	if err != nil || !exists {
		return
	}
	var root map[string]jsontext.Value
	if json.Unmarshal(data, &root) != nil {
		return
	}
	version, ok := snapshotUintValue(root["version"])
	if !ok || version != DetachedFileVersion {
		return
	}
	rawPages, ok := snapshotArray(root["pages"])
	if !ok {
		if _, present := root["pages"]; present {
			return
		}
		rawPages = nil
	}
	var restored []DetachedPage
	for _, raw := range rawPages {
		var entry DetachedPage
		if raw.Kind() != '{' || json.Unmarshal(raw, &entry) != nil {
			continue
		}
		if !validSessionID(entry.Session) || entry.Index == nil || entry.Ordinal == 0 || entry.Total <= *entry.Index || entry.OriginTotal <= entry.Origin {
			continue
		}
		restored = append(restored, entry)
	}
	for len(restored) > MaxDetachedPages {
		restored = restored[1:]
	}
	s.pager().DetachedPages = restored
}

func (s *ClientState) loadDetachedPages() { s.LoadDetachedPages(s.Snapshot) }

// SaveDetachedPages persists only entries whose side page arrived.
func (s *ClientState) SaveDetachedPages() {
	path := s.detachedPagesPath(s.Snapshot)
	if path == "" {
		return
	}
	entries := make([]DetachedPage, 0)
	for _, entry := range s.pager().DetachedPages {
		if entry.Index != nil {
			entries = append(entries, entry)
		}
	}
	if len(entries) > MaxDetachedPages {
		entries = entries[len(entries)-MaxDetachedPages:]
	}
	payload := struct {
		Version uint64         `json:"version"`
		Pages   []DetachedPage `json:"pages"`
	}{Version: DetachedFileVersion, Pages: entries}
	data, err := json.Marshal(payload)
	if err != nil || len(data) > MaxDetachedFileBytes {
		return
	}
	_ = WritePrivateAtomic(path, data)
}

func (s *ClientState) saveDetachedPages() { s.SaveDetachedPages() }

// RecallQueued pops the newest follow-up so the composer can edit it again.
func (s *ClientState) RecallQueued() (QueuedPrompt, bool) {
	if len(s.Queued) == 0 {
		return QueuedPrompt{}, false
	}
	last := s.Queued[len(s.Queued)-1]
	s.Queued = s.Queued[:len(s.Queued)-1]
	return last, true
}

func (s *ClientState) clearSelection() {
	s.Selection = nil
	s.TranscriptSelection = nil
}

// ClearSelection drops the mouse highlight after scroll or content changes.
func (s *ClientState) ClearSelection() { s.clearSelection() }

func clampInt(value, low, high int) int {
	if high < low {
		return low
	}
	if value < low {
		return low
	}
	if value > high {
		return high
	}
	return value
}

func saturatingAddSigned(value, delta int) int {
	if delta >= 0 {
		if value > int(^uint(0)>>1)-delta {
			return int(^uint(0) >> 1)
		}
		return value + delta
	}
	if delta < -value {
		return 0
	}
	return value + delta
}

// MoveTranscriptCaret moves the output selection caret and scrolls at edges.
func (s *ClientState) MoveTranscriptCaret(dx, dy int) {
	area := s.TranscriptArea
	if area == nil || area.Width <= 0 || area.Height <= 0 {
		return
	}
	top := s.TranscriptViewRows
	last := top + area.Height - 1
	x, y := 0, top
	if s.TranscriptCaret != nil {
		x, y = s.TranscriptCaret.Column, s.TranscriptCaret.Row
	}
	x = min(saturatingAddSigned(x, dx), area.Width-1)
	y = saturatingAddSigned(clampInt(y, top, last), dy)
	if y < top && s.ScrolledBack() < s.MaxScroll() {
		s.ScrollUp(1)
	} else if y > last && s.ScrolledBack() > 0 {
		s.ScrollDown(1)
	} else {
		y = clampInt(y, top, last)
	}
	point := TranscriptPoint{Column: x, Row: y}
	s.TranscriptCaret = &point
	if s.TranscriptSelection != nil {
		s.TranscriptSelection.End = point
	}
}

// FocusTranscriptAt focuses the output when a click lands in its body.
func (s *ClientState) FocusTranscriptAt(column, row int) *TranscriptPoint {
	cell := s.TranscriptCell(column, row)
	s.TranscriptFocused = cell != nil
	if cell != nil {
		copy := *cell
		s.TranscriptCaret = &copy
	}
	return cell
}

// TranscriptCell converts a screen cell to a transcript content cell.
func (s *ClientState) TranscriptCell(column, row int) *TranscriptPoint {
	area := s.TranscriptArea
	if area == nil || column < area.X || column >= area.X+max(0, area.Width) || row < area.Y || row >= area.Y+max(0, area.Height) {
		return nil
	}
	return &TranscriptPoint{Column: column - area.X, Row: s.TranscriptViewRows + (row - area.Y)}
}

// TranscriptScreen converts a transcript content cell back to a screen cell.
func (s *ClientState) TranscriptScreen(cell TranscriptPoint) (CellPoint, bool) {
	area := s.TranscriptArea
	if area == nil || area.Height <= 0 {
		return CellPoint{}, false
	}
	row := cell.Row - s.TranscriptViewRows
	if row < 0 || row >= area.Height {
		return CellPoint{}, false
	}
	return CellPoint{Column: area.X + cell.Column, Row: area.Y + row}, true
}

// TranscriptCellClamped clamps a drag point to the transcript body.
func (s *ClientState) TranscriptCellClamped(column, row int) *TranscriptPoint {
	area := s.TranscriptArea
	if area == nil || area.Width <= 0 || area.Height <= 0 {
		return nil
	}
	if cell := s.TranscriptCell(column, row); cell != nil {
		return cell
	}
	relativeColumn := clampInt(column, area.X, area.X+area.Width-1) - area.X
	relativeRow := clampInt(row, area.Y, area.Y+area.Height-1) - area.Y
	return &TranscriptPoint{Column: relativeColumn, Row: s.TranscriptViewRows + relativeRow}
}

func (s *ClientState) ActiveScroll() *uint16 {
	if s.pageSelected() {
		return &s.pager().Scroll
	}
	return &s.TranscriptScroll
}

func (s *ClientState) MaxScroll() uint16 {
	if s.pageSelected() {
		return s.PageMaxScroll
	}
	return s.TranscriptMaxScroll
}

// ScrolledBack counts rows between the active viewport and its latest line.
func (s *ClientState) ScrolledBack() uint16 {
	if s.pageSelected() {
		return s.pager().Scroll
	}
	return s.TranscriptScroll
}

func (s *ClientState) scrollHintAt(column, row int) bool {
	area := s.ScrollHint
	return area != nil && column >= area.X && column < area.X+max(0, area.Width) && row >= area.Y && row < area.Y+max(0, area.Height)
}

// ScrollHintAt reports whether a click hits the drawn return-to-latest hint.
func (s *ClientState) ScrollHintAt(column, row int) bool { return s.scrollHintAt(column, row) }

// ScrollPageTop requests the first line and widens the live entry window so the
// prompt that opened the interaction stays reachable.
func (s *ClientState) ScrollPageTop() {
	if !s.pageSelected() {
		for i := len(s.View.Entries) - 1; i >= 0; i-- {
			if s.View.Entries[i].Role == "user" {
				needed := len(s.View.Entries) - i
				s.transcriptWindow = max(s.transcriptWindow, needed)
				break
			}
		}
	}
	*s.ActiveScroll() = ^uint16(0)
}

// ScrollPageBottom returns the active view to its latest line.
func (s *ClientState) ScrollPageBottom() { *s.ActiveScroll() = 0 }

// HoldTranscriptPosition keeps a scrolled reader on the same output rows as new
// lines arrive off the last line.
func (s *ClientState) HoldTranscriptPosition() {
	bottom := s.TranscriptMaxScroll
	if s.TranscriptAnchor != nil && !s.pageSelected() && s.TranscriptScroll > 0 {
		grown := uint16(0)
		if bottom > *s.TranscriptAnchor {
			grown = bottom - *s.TranscriptAnchor
		}
		s.TranscriptScroll = min(saturatingAddUint16(s.TranscriptScroll, grown), bottom)
	}
	anchor := bottom
	s.TranscriptAnchor = &anchor
}

func saturatingAddUint16(a, b uint16) uint16 {
	if b > ^uint16(0)-a {
		return ^uint16(0)
	}
	return a + b
}

// LoadPage receives the session captured with the read request, not from page
// body metadata. Main-session reads pass nil even if the UI moved meanwhile.
// A reader scrolled back keeps that offset when a saved page replaces the live
// transcript.
func (s *ClientState) LoadPage(raw jsontext.Value, followLatest bool, session *string) error {
	held := uint16(0)
	if !s.pageSelected() {
		held = s.TranscriptScroll
	}
	if err := s.pager().LoadFrom(raw, followLatest, session); err != nil {
		return err
	}
	if held > 0 && s.pageSelected() && s.pager().Scroll == 0 {
		s.pager().Scroll = held
	}
	return nil
}

// TranscriptWindow returns the number of live entries the renderer keeps.
func (s *ClientState) TranscriptWindow() int { return s.transcriptWindowSize() }

func (s *ClientState) widenTranscriptWindow() bool {
	current := s.TranscriptWindow()
	if current >= len(s.View.Entries) {
		return false
	}
	doubled := current
	if doubled > int(^uint(0)>>1)/2 {
		doubled = int(^uint(0) >> 1)
	} else {
		doubled *= 2
	}
	s.transcriptWindow = min(doubled, len(s.View.Entries))
	return true
}

// ScrollUp moves up by lines; pressing at the real top doubles the visible
// entry window until older content is included.
func (s *ClientState) ScrollUp(lines uint16) {
	maximum := s.MaxScroll()
	scroll := s.ActiveScroll()
	current := *scroll
	if min(current, maximum) >= maximum && maximum > 0 && s.widenTranscriptWindow() {
		*scroll = ^uint16(0)
		return
	}
	*scroll = min(saturatingAddUint16(min(current, maximum), lines), maximum)
}

// ScrollDown moves down by lines without passing the latest line.
func (s *ClientState) ScrollDown(lines uint16) {
	maximum := s.MaxScroll()
	scroll := s.ActiveScroll()
	current := min(*scroll, maximum)
	if lines >= current {
		*scroll = 0
	} else {
		*scroll = current - lines
	}
}

func (s *ClientState) WheelUp()   { s.ScrollUp(3) }
func (s *ClientState) WheelDown() { s.ScrollDown(3) }

func collapsibleKind(kind string) bool {
	return kind == KindTool || kind == KindError || kind == KindSkill || kind == KindThinking
}

// ToggleAllBlocks flips the global detail preference and clears per-block overrides.
func (s *ClientState) ToggleAllBlocks() {
	s.Preferences.ToolDetails = !s.Preferences.ToolDetails
	s.Blocks.ClearOverrides()
}

// ToggleLastBlock flips the newest collapsible block.
func (s *ClientState) ToggleLastBlock() bool {
	blocks := s.sectionBlocks()
	for i := len(blocks) - 1; i >= 0; i-- {
		if collapsibleKind(blocks[i].Section.Kind) {
			s.Blocks.Focus(blocks[i].ID)
			s.Blocks.Toggle(blocks[i].ID, s.Preferences.ToolDetails)
			return true
		}
	}
	return false
}

// ToggleFocusedBlock flips the focused block if it is still collapsible and
// visible. It clears stale focus and returns nil when there is no live target.
func (s *ClientState) ToggleFocusedBlock() *bool {
	id, ok := s.Blocks.Focused()
	if !ok {
		return nil
	}
	found := false
	for _, block := range s.sectionBlocks() {
		if block.ID == id && collapsibleKind(block.Section.Kind) {
			found = true
			break
		}
	}
	if !found {
		s.Blocks.ClearFocus()
		return nil
	}
	value := s.Blocks.Toggle(id, s.Preferences.ToolDetails)
	return &value
}

// FocusBlockAt focuses the block whose header contains the cell.
func (s *ClientState) FocusBlockAt(column, row int) bool {
	return s.Blocks.FocusAt(column, row) != nil
}

// ToggleBlockAt toggles the block whose header contains the cell.
func (s *ClientState) ToggleBlockAt(column, row int) *bool {
	return s.Blocks.ToggleAt(column, row, s.Preferences.ToolDetails)
}

func (s *ClientState) workingPhase() string {
	if s.CancellationRequested {
		return "Cancelling"
	}
	if s.Approval != nil {
		return "Waiting for Approval"
	}
	if strings.HasPrefix(s.Status, "Running ") {
		return "Running Tool (" + strings.TrimPrefix(s.Status, "Running ") + ")"
	}
	switch s.Status {
	case "Model running", "Waiting for model", "Queued":
		return "Waiting for Model"
	case "Thinking":
		return "Thinking"
	case "Receiving model output":
		return "Responding"
	case "Tool completed":
		return "Tool Completed"
	case "Tool failed":
		return "Tool Failed"
	case "Skill loaded":
		return "Tool Completed (Skill Loaded)"
	case "Compacting context":
		return "Compacting Context"
	default:
		return s.Status
	}
}

func formatActivityElapsed(duration time.Duration) string {
	seconds := duration / time.Second
	return fmt.Sprintf("%02dh %02dm %02ds", seconds/3600, seconds/60%60, seconds%60)
}

func elapsedOrWall(now time.Time, elapsed time.Duration) int64 {
	if elapsed == 0 {
		return time.Now().UnixMilli()
	}
	return elapsed.Milliseconds()
}

func (s *ClientState) phaseStatus(phase string, elapsed time.Duration) string {
	formatted := formatActivityElapsed(elapsed)
	if phase == "Compacting Context" && s.IsCompacting() {
		stage := ""
		if current := s.CompactionStage(); current != nil {
			stage = " (" + *current + ")"
		}
		return "Compacting Context" + stage + " - " + formatted
	}
	active := false
	for _, prefix := range []string{"Waiting for Model", "Thinking", "Responding", "Running Tool", "Tool ", "Compacting"} {
		if strings.HasPrefix(phase, prefix) {
			active = true
			break
		}
	}
	switch {
	case active && s.Activity.Started():
		return "Working - " + formatted + " - " + phase
	case active:
		return "Working - " + phase
	case s.Activity.Started():
		return phase + " | " + formatted
	default:
		return phase
	}
}

// WorkingStatus renders the spinner and phase text for the current activity.
func (s *ClientState) WorkingStatus(now time.Time) string {
	if !s.Busy && !s.IsCompacting() {
		return s.Status
	}
	phase := s.workingPhase()
	var compactionStart *time.Time
	if s.ManualPhase.Started != nil {
		compactionStart = s.ManualPhase.Started
	} else if s.TurnPhase.Started != nil {
		compactionStart = s.TurnPhase.Started
	}
	var elapsed time.Duration
	if compactionStart != nil && (!s.Busy || phase == "Compacting Context") {
		elapsed = max(now.Sub(*compactionStart), 0)
	} else {
		elapsed = s.Activity.Elapsed(now)
	}
	frames := [4]string{"⠋", "⠙", "⠹", "⠸"}
	if CurrentTheme(s.Preferences.Colors).ASCII {
		frames = [4]string{"|", "/", "-", "\\"}
	}
	hint := ""
	if s.CancelPrompt {
		hint = " | Esc again to interrupt"
	}
	spinner := frames[(elapsedOrWall(now, elapsed)/250)%4]
	status := s.phaseStatus(phase, elapsed)
	return spinner + " " + status + hint
}

// CommandNote shows a short command result as a notice above the composer. A
// long or multiline report becomes a saved output block instead.
func (s *ClientState) CommandNote(text string) {
	text = Sanitize(text)
	s.HelpScroll = nil
	s.HelpSearch = nil
	if len(rustLines(text)) > 1 || len([]rune(text)) > 160 {
		s.RecordCommandOutput(text)
		s.View.Entries = append(s.View.Entries, Entry{Role: "command", Text: text})
		s.CommandNoteText = nil
		return
	}
	note := strings.Join(strings.Fields(text), " ")
	s.Note(note, time.Now())
	noteRunes := []rune(note)
	if len(noteRunes) > MaxCommandNoteChars {
		noteRunes = append(noteRunes[:MaxCommandNoteChars-1], '…')
		note = string(noteRunes)
	}
	s.CommandNoteText = &note
}

func (s *ClientState) CommandBlock(text string) { s.CommandNote(text) }

// LocalBlock adds a sanitized host or command block to the local view.
func (s *ClientState) LocalBlock(kind, text string) {
	role := "command"
	if kind == "job" {
		role = "job"
	}
	cleaned := Sanitize(text)
	s.HelpScroll = nil
	s.HelpSearch = nil
	s.View.Entries = append(s.View.Entries, Entry{Role: role, Text: cleaned})
	s.CommandNoteText = nil
}

func (s *ClientState) localBlock(kind, text string) { s.LocalBlock(kind, text) }

// MarkDetached marks the live view as a side question until the next normal
// submission or the server's page confirmation.
func (s *ClientState) MarkDetached() { s.pager().Detached = true }

// ContinuingDetached starts a same-session continuation while the detached
// page and its context stay on screen.
func (s *ClientState) ContinuingDetached(now time.Time) {
	s.Busy = true
	s.Submissions = saturatingAdd(s.Submissions, 1)
	s.CancelPrompt = false
	s.CancellationRequested = false
	s.Note("Continuing detached context...", now)
	s.clearSelection()
	s.InteractionOutputStart = s.OutputTokens
	s.InteractionContextStart = s.ContextTokens
	s.Status = "Waiting for model"
	s.ActiveTurn = nil
	s.Activity = Activity{}
}

// HandleResult applies a server response envelope and records error notices.
func (s *ClientState) HandleResult(raw jsontext.Value, now time.Time) error {
	var value map[string]jsontext.Value
	if json.Unmarshal(raw, &value) != nil {
		return s.AcceptResult(raw, now)
	}
	if errorValue, ok := value["error"]; ok {
		errorObject, _ := snapshotObject(errorValue)
		message, ok := snapshotString(errorObject["message"])
		if !ok {
			message = "server error"
		}
		s.Note(message, now)
		return nil
	}
	if result, ok := value["result"]; ok {
		var resultMap map[string]jsontext.Value
		if json.Unmarshal(result, &resultMap) == nil {
			if _, hasState := resultMap["state"]; hasState {
				if err := s.AcceptResult(result, now); err != nil {
					return err
				}
				s.Status = "Ready"
				return nil
			}
			if _, hasSession := resultMap["session"]; hasSession && resultMap["accepted"] == nil && s.Busy {
				if snap, ok := snapshotObject(result); ok {
					s.Snapshot = snap
					s.trackCacheRoute()
				}
				return nil
			}
		}
		return s.AcceptResult(result, now)
	}
	return s.AcceptResult(raw, now)
}
