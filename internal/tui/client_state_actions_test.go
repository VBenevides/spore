package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestQueuedPromptRecallAndSessionImageDir(t *testing.T) {
	var s ClientState
	s.Queued = append(s.Queued, NewQueuedPrompt("first", nil))
	s.Queued = append(s.Queued, NewQueuedPrompt("second", []string{"a.png"}))
	recalled, ok := s.RecallQueued()
	if !ok || recalled.Text != "second" || len(recalled.Attachments) != 1 || recalled.Attachments[0] != "a.png" || len(s.Queued) != 1 || s.Queued[0].Text != "first" {
		t.Fatal(recalled, ok, s.Queued)
	}
	if recalled, ok := s.RecallQueued(); !ok || recalled.Text != "first" {
		t.Fatal(recalled, ok)
	}
	if _, ok := s.RecallQueued(); ok {
		t.Fatal("empty queue recalled")
	}
	stateDir := t.TempDir()
	s.Snapshot = map[string]jsontext.Value{"state_dir": jsontext.Value(stringQuote(t, stateDir)), "session": jsontext.Value(`"SessionAAA"`)}
	path, ok := s.SessionImagesDir()
	if !ok || path != filepath.Join(stateDir, "sessions", "SessionAAA", "images") {
		t.Fatal(path, ok)
	}
	s.Snapshot["session"] = jsontext.Value(`"bad/session"`)
	if _, ok := s.SessionImagesDir(); ok {
		t.Fatal("unsafe session accepted")
	}
	s.Snapshot["session"] = jsontext.Value(`"SessionAAA"`)
	s.Snapshot["state_dir"] = jsontext.Value(`"/tmp/a\u0000b"`)
	if _, ok := s.SessionImagesDir(); ok {
		t.Fatal("NUL path accepted")
	}
}

func TestDetachedRegistryPersistenceAndValidation(t *testing.T) {
	dir := t.TempDir()
	state := &ClientState{Snapshot: map[string]jsontext.Value{
		"state_dir": jsontext.Value(stringQuote(t, dir)),
		"session":   jsontext.Value(`"SessionAAA"`),
	}}
	path := filepath.Join(dir, "sessions", "SessionAAA", DetachedFileName)
	makePage := func(session string, index *uint, total, origin, originTotal, ordinal uint) DetachedPage {
		return DetachedPage{Session: session, Index: index, Total: total, Origin: origin, OriginTotal: originTotal, Ordinal: ordinal}
	}
	valid := makePage("side-one", uintPointer(0), 1, 0, 4, 1)
	invalid := []DetachedPage{
		makePage("bad/session", uintPointer(0), 1, 0, 4, 1),
		makePage("side-nil", nil, 1, 0, 4, 1),
		makePage("side-zero", uintPointer(0), 1, 0, 4, 0),
		makePage("side-total", uintPointer(1), 1, 0, 4, 1),
		makePage("side-origin", uintPointer(0), 1, 2, 2, 1),
	}
	pages := append([]DetachedPage{valid}, invalid...)
	data, err := json.Marshal(map[string]any{"version": 1, "pages": pages})
	if err != nil {
		t.Fatal(err)
	}
	if err := WritePrivateAtomic(path, data); err != nil {
		t.Fatal(err)
	}
	state.LoadDetachedPages(state.Snapshot)
	if len(state.pager().DetachedPages) != 1 || state.pager().DetachedPages[0].Session != "side-one" {
		t.Fatal("valid/invalid detached entries", state.pager().DetachedPages)
	}
	// A malformed file and a wrong version restore nothing.
	for _, raw := range []string{`{"version":2,"pages":[]}`, `{"version":1,"pages":"bad"}`, `not json`, `{"pages":[]}`} {
		if err := os.WriteFile(path, []byte(raw), 0o600); err != nil {
			t.Fatal(err)
		}
		state.pager().DetachedPages = []DetachedPage{valid}
		state.LoadDetachedPages(state.Snapshot)
		if len(state.pager().DetachedPages) != 0 {
			t.Fatal("invalid registry loaded", raw, state.pager().DetachedPages)
		}
	}
	// More than 64 valid entries keeps the newest tail.
	var many []DetachedPage
	for i := 0; i < MaxDetachedPages+5; i++ {
		many = append(many, makePage("side-"+strings.Repeat("a", i+1), uintPointer(0), 1, 0, 1, 1))
	}
	data, err = json.Marshal(map[string]any{"version": 1, "pages": many})
	if err != nil || len(data) > MaxDetachedFileBytes {
		t.Fatal(err, len(data))
	}
	if err := WritePrivateAtomic(path, data); err != nil {
		t.Fatal(err)
	}
	state.LoadDetachedPages(state.Snapshot)
	if len(state.pager().DetachedPages) != MaxDetachedPages || state.pager().DetachedPages[0].Session != many[5].Session || state.pager().DetachedPages[MaxDetachedPages-1].Session != many[len(many)-1].Session {
		t.Fatal("registry tail", len(state.pager().DetachedPages))
	}
	// Save drops entries whose side page never arrived and writes a JSON array.
	state.pager().DetachedPages = []DetachedPage{makePage("pending", nil, 0, 0, 1, 2), valid}
	state.SaveDetachedPages()
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var saved struct {
		Version uint64         `json:"version"`
		Pages   []DetachedPage `json:"pages"`
	}
	if err := json.Unmarshal(raw, &saved); err != nil || saved.Version != 1 || len(saved.Pages) != 1 || saved.Pages[0].Session != "side-one" {
		t.Fatal(string(raw), err)
	}
	state.pager().DetachedPages = nil
	state.SaveDetachedPages()
	raw, _ = os.ReadFile(path)
	if !strings.Contains(string(raw), `"pages":[]`) {
		t.Fatal("empty pages must encode as an array", string(raw))
	}
	// A symlink target is never read or overwritten.
	other := filepath.Join(dir, "other.json")
	if err := os.WriteFile(other, []byte(`{"version":1,"pages":[]}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(other, path); err != nil {
		t.Fatal(err)
	}
	state.pager().DetachedPages = []DetachedPage{valid}
	state.LoadDetachedPages(state.Snapshot)
	if len(state.pager().DetachedPages) != 0 {
		t.Fatal("symlink registry loaded")
	}
	state.SaveDetachedPages()
	if info, err := os.Lstat(path); err != nil || info.Mode()&os.ModeSymlink == 0 {
		t.Fatal("symlink target replaced", info, err)
	}
}

func TestTranscriptSelectionGeometryAndFocus(t *testing.T) {
	var s ClientState
	area := Rect{2, 3, 10, 5}
	s.TranscriptArea = &area
	s.TranscriptViewRows = 4
	if cell := s.TranscriptCell(3, 4); cell == nil || cell.Column != 1 || cell.Row != 5 {
		t.Fatal(cell)
	}
	if s.TranscriptCell(1, 4) != nil || s.TranscriptCell(12, 4) != nil || s.TranscriptCell(3, 8) != nil {
		t.Fatal("outside cell accepted")
	}
	if point, ok := s.TranscriptScreen(TranscriptPoint{Column: 1, Row: 5}); !ok || point != (CellPoint{3, 4}) {
		t.Fatal(point, ok)
	}
	if _, ok := s.TranscriptScreen(TranscriptPoint{Column: 0, Row: 3}); ok {
		t.Fatal("row above area accepted")
	}
	if _, ok := s.TranscriptScreen(TranscriptPoint{Column: 0, Row: 9}); ok {
		t.Fatal("row below area accepted")
	}
	if clamped := s.TranscriptCellClamped(0, 0); clamped == nil || clamped.Column != 0 || clamped.Row != 4 {
		t.Fatal(clamped)
	}
	if clamped := s.TranscriptCellClamped(100, 100); clamped == nil || clamped.Column != 9 || clamped.Row != 8 {
		t.Fatal(clamped)
	}
	s.TranscriptSelection = &TranscriptSelection{Start: TranscriptPoint{0, 4}}
	s.MoveTranscriptCaret(-2, 0)
	if s.TranscriptCaret == nil || *s.TranscriptCaret != (TranscriptPoint{0, 4}) || s.TranscriptSelection.End != *s.TranscriptCaret {
		t.Fatal("caret clamp", s.TranscriptCaret, s.TranscriptSelection)
	}
	s.MoveTranscriptCaret(100, 0)
	if s.TranscriptCaret.Column != 9 {
		t.Fatal("caret x clamp", s.TranscriptCaret)
	}
	// Scrolling at a selection edge changes the viewport.
	s.TranscriptMaxScroll = 12
	s.TranscriptScroll = 2
	s.TranscriptCaret = &TranscriptPoint{Column: 0, Row: 8}
	s.MoveTranscriptCaret(0, 1)
	if s.TranscriptScroll != 1 || s.TranscriptCaret.Row != 9 {
		t.Fatal("edge scroll", s.TranscriptScroll, s.TranscriptCaret)
	}
	if point := s.FocusTranscriptAt(4, 5); point == nil || !s.TranscriptFocused || *point != (TranscriptPoint{2, 6}) {
		t.Fatal(point, s.TranscriptFocused)
	}
	before := s.TranscriptCaret
	if point := s.FocusTranscriptAt(0, 0); point != nil || s.TranscriptFocused || s.TranscriptCaret != before {
		t.Fatal("outside click", point, s.TranscriptFocused)
	}
	s.TranscriptSelection = &TranscriptSelection{Start: TranscriptPoint{0, 0}}
	s.Selection = &ScreenSelection{Start: CellPoint{1, 1}}
	s.ClearSelection()
	if s.Selection != nil || s.TranscriptSelection != nil {
		t.Fatal("selection not cleared")
	}
}

func TestTranscriptScrollWindowAndHeldPosition(t *testing.T) {
	var s ClientState
	s.TranscriptMaxScroll = 12
	s.TranscriptScroll = 5
	s.ScrollUp(4)
	if s.TranscriptScroll != 9 {
		t.Fatal("scroll up", s.TranscriptScroll)
	}
	s.WheelUp()
	if s.TranscriptScroll != 12 {
		t.Fatal("wheel clamps", s.TranscriptScroll)
	}
	s.WheelDown()
	if s.TranscriptScroll != 9 {
		t.Fatal("scroll down", s.TranscriptScroll)
	}
	s.ScrollPageBottom()
	if s.TranscriptScroll != 0 {
		t.Fatal("scroll bottom", s.TranscriptScroll)
	}
	// At the top, the next press widens the entry window when older entries exist.
	for i := 0; i < 200; i++ {
		role := "assistant"
		if i == 0 {
			role = "user"
		}
		s.View.Entries = append(s.View.Entries, Entry{Role: role, Text: "x"})
	}
	s.TranscriptScroll = 12
	s.ScrollUp(1)
	if s.TranscriptScroll != ^uint16(0) || s.transcriptWindow != 200 {
		t.Fatal("window widen", s.TranscriptScroll, s.transcriptWindow)
	}
	s.ScrollUp(1)
	if s.TranscriptScroll != 12 {
		t.Fatal("sentinel collapsed", s.TranscriptScroll)
	}
	s.ScrollPageTop()
	if s.TranscriptScroll != ^uint16(0) {
		t.Fatal("page top sentinel")
	}
	s.View.Entries = s.View.Entries[:180]
	s.transcriptWindow = 10
	s.TranscriptScroll = 0
	s.ScrollPageTop()
	if s.transcriptWindow != 180 {
		t.Fatal("page top includes prompt", s.transcriptWindow)
	}
	// Holding a scrolled view compensates for new rows below it.
	s.TranscriptMaxScroll = 20
	anchor := uint16(12)
	s.TranscriptAnchor = &anchor
	s.TranscriptScroll = 3
	s.HoldTranscriptPosition()
	if s.TranscriptScroll != 11 || s.TranscriptAnchor == nil || *s.TranscriptAnchor != 20 {
		t.Fatal("hold position", s.TranscriptScroll, s.TranscriptAnchor)
	}
	s.TranscriptScroll = 0
	old := *s.TranscriptAnchor
	s.HoldTranscriptPosition()
	if s.TranscriptScroll != 0 {
		t.Fatal("reader on last line should follow")
	}
	// A durable page keeps the live offset when it replaces a scrolled view.
	s.TranscriptScroll = 4
	s.TranscriptMaxScroll = 9
	if err := s.LoadPage(jsontext.Value(`{"index":0,"offset":0,"total":1,"text":"saved"}`), false, nil); err != nil {
		t.Fatal(err)
	}
	if !s.pageSelected() || s.pager().Scroll != 4 {
		t.Fatal("page held offset", s.pager().Scroll, s.pageSelected())
	}
	s.PageMaxScroll = 7
	s.ScrollDown(10)
	if s.pager().Scroll != 0 {
		t.Fatal("page scroll down")
	}
	s.HoldTranscriptPosition()
	if s.TranscriptAnchor == nil || *s.TranscriptAnchor != 9 || *s.TranscriptAnchor == old {
		// Hold updates the anchor even when a page hides the live offset.
		if s.TranscriptScroll != 4 {
			t.Fatal("page hold changed live scroll")
		}
	}
	s.ClearSelection()
	s.ScrollPageTop()
	if s.pager().Scroll != ^uint16(0) {
		t.Fatal("page top")
	}
}

func TestWorkingStatusAndNoticeStrip(t *testing.T) {
	now := time.Now()
	var s ClientState
	s.Preferences = DefaultPreferences()
	s.Busy = true
	s.Status = "Model running"
	s.Activity.Start(now.Add(-1500 * time.Millisecond))
	status := s.WorkingStatus(now)
	if status != "⠹ Working - 00h 00m 01s - Waiting for Model" {
		t.Fatal(status)
	}
	s.CancelPrompt = true
	if got := s.WorkingStatus(now); !strings.HasSuffix(got, " | Esc again to interrupt") {
		t.Fatal(got)
	}
	s.CancelPrompt = false
	s.Status = "Thinking"
	if got := s.WorkingStatus(now); !strings.Contains(got, "Working - 00h 00m 01s - Thinking") {
		t.Fatal(got)
	}
	s.Status = "Running bash"
	if got := s.WorkingStatus(now); !strings.Contains(got, "Running Tool (bash)") {
		t.Fatal(got)
	}
	s.Approval = &protocol.ApprovalRequest{}
	if got := s.WorkingStatus(now); !strings.Contains(got, "Waiting for Approval |") {
		t.Fatal(got)
	}
	s.Approval = nil
	s.CancellationRequested = true
	if got := s.WorkingStatus(now); !strings.Contains(got, "Cancelling |") {
		t.Fatal(got)
	}
	s.CancellationRequested = false
	// Idle status is returned unchanged.
	s.Busy = false
	s.Status = "Ready"
	if s.WorkingStatus(now) != "Ready" {
		t.Fatal("idle status changed")
	}
	// Manual compaction uses its own clock and stage.
	s.ManualPhase.Started = ptrTime(now.Add(-2 * time.Second))
	stage := "summarizing"
	s.ManualPhase.Stage = &stage
	s.Status = "Compacting context"
	t.Setenv("SPORE_ASCII", "1")
	if got := s.WorkingStatus(now); got != "| Compacting Context (summarizing) - 00h 00m 02s" {
		t.Fatal(got)
	}
	// Notices expire after ten seconds and keep the last twenty.
	for i := 0; i < 25; i++ {
		s.Note("notice "+string(rune('a'+i)), now)
	}
	if len(s.Notes) != 20 || s.Notes[0] != "notice f" {
		t.Fatal(len(s.Notes), s.Notes[0])
	}
	if s.ExpireNotices(now.Add(NoticeTTL - time.Millisecond)) {
		t.Fatal("expired early")
	}
	if !s.ExpireNotices(now.Add(NoticeTTL)) || len(s.Notes) != 0 || !s.NoticeDeadline.IsZero() {
		t.Fatal("notices did not expire")
	}
}

func ptrTime(value time.Time) *time.Time { return &value }

func TestCommandNoteLocalBlockAndSubmittedIntegration(t *testing.T) {
	var s ClientState
	s.Preferences = DefaultPreferences()
	now := time.Now()
	s.Snapshot = map[string]jsontext.Value{
		"state_dir": jsontext.Value(stringQuote(t, t.TempDir())),
		"session":   jsontext.Value(`"SessionAAA"`),
	}
	help := uint16(2)
	s.HelpScroll = &help
	search := "x"
	s.HelpSearch = &search
	s.CommandNote("  first   line\u001b[31m ")
	note := s.CommandNoteText
	if note == nil || *note != "first line[31m" || s.HelpScroll != nil || s.HelpSearch != nil || len(s.View.Entries) != 0 || len(s.Notes) != 1 || s.Notes[0] != *note {
		t.Fatal(note, s.HelpScroll, s.View.Entries)
	}
	// Multiline or long output adds a saved block but no notice text.
	s.CommandNote("one\ntwo")
	if _, exists, err := ReadPrivateBytes(s.commandOutputPath(), MaxCommandOutputBytes); err != nil || !exists {
		t.Fatal("command output not persisted", exists, err)
	}
	if s.CommandNoteText != nil || len(s.View.Entries) != 1 {
		t.Fatal("multiline note kept", s.CommandNoteText, len(s.View.Entries))
	}
	long := strings.Repeat("x", 600)
	s.CommandNote(long)
	if s.CommandNoteText != nil || len(s.View.Entries) != 2 || s.View.Entries[1].Text != long {
		t.Fatal("long note should be omitted while text is kept", s.CommandNoteText, len(s.View.Entries))
	}
	s.Note("automatic", now)
	if s.CommandNoteText != nil {
		t.Fatal("notice did not clear command note")
	}
	s.CommandNote("again")
	s.LocalBlock("job", "job \u001b[31mtext")
	if s.CommandNoteText != nil || s.View.Entries[len(s.View.Entries)-1].Role != "job" || strings.Contains(s.View.Entries[len(s.View.Entries)-1].Text, "\x1b") {
		t.Fatal("local block", s.CommandNoteText, s.View.Entries[len(s.View.Entries)-1])
	}
	// Submission advances live command output so a later turn never owns it.
	s.CommandOutput = []SavedCommandBlock{{Text: "live", Submission: s.Submissions}}
	s.Submissions = 3
	s.CommandOutput[0].Submission = 3
	s.Blocks.Focus("x")
	s.Selection = &ScreenSelection{Start: CellPoint{0, 0}}
	s.TranscriptSelection = &TranscriptSelection{Start: TranscriptPoint{0, 0}}
	s.View.Entries = append(s.View.Entries, Entry{Role: "tool", Text: "old"})
	s.Submitted("next question", []string{"a.png"})
	focused, focusedOK := s.Blocks.Focused()
	if s.Submissions != 4 || s.CommandOutput[0].Submission != 4 || focusedOK || s.Selection != nil || s.TranscriptSelection != nil {
		_ = focused
		t.Fatal("submission cleanup", s.Submissions, s.CommandOutput, s.Selection)
	}
	if len(s.View.Entries) != 1 || s.View.Entries[0].Role != "user" || s.View.Entries[0].Text != "next question" || len(s.View.Entries[0].Images) != 1 {
		t.Fatal("submission entries", s.View.Entries)
	}
	if !s.Busy || s.Status != "Waiting for model" {
		t.Fatal("submission status", s.Status)
	}
	// Continuing a detached page keeps the live page and context.
	s.Busy = false
	s.Status = "Ready"
	s.ContinuingDetached(now)
	if !s.Busy || s.ActiveTurn != nil || s.Status != "Waiting for model" || s.CommandNoteText != nil {
		t.Fatal("detached continuation", s.Status, s.Notes)
	}
	s.MarkDetached()
	if !s.pager().Detached {
		t.Fatal("detached marker")
	}
}

func TestBlockTogglesAndStaleFocus(t *testing.T) {
	var s ClientState
	s.Preferences = DefaultPreferences()
	s.View.Entries = []Entry{
		{Role: "assistant", Text: "answer"},
		{Role: "tool", Text: "tool one"},
		{Role: "thinking", Text: "thinking"},
	}
	if !s.ToggleLastBlock() {
		t.Fatal("no last block")
	}
	focused, ok := s.Blocks.Focused()
	if !ok || focused == "" || !s.Blocks.Expanded(focused, s.Preferences.ToolDetails) {
		t.Fatal("last block not toggled", focused)
	}
	if next := s.ToggleFocusedBlock(); next == nil || *next {
		t.Fatal("focused block toggle", next)
	}
	s.ToggleAllBlocks()
	if !s.Preferences.ToolDetails || s.Blocks.Overrides() != 0 {
		t.Fatal("global toggle", s.Preferences.ToolDetails, s.Blocks.Overrides())
	}
	if next := s.ToggleFocusedBlock(); next == nil || *next {
		// Global toggle cleared overrides but kept focus; toggle starts from new default true.
		t.Fatal("focused after global toggle", next)
	}
	s.View.Entries = []Entry{{Role: "assistant", Text: "only"}}
	if next := s.ToggleFocusedBlock(); next != nil {
		t.Fatal("stale focus stayed", next)
	}
	if _, ok := s.Blocks.Focused(); ok {
		t.Fatal("stale focus not cleared")
	}
	if s.ToggleLastBlock() {
		t.Fatal("assistant block is not collapsible")
	}
	// Pointer hits focus and toggle the newest overlapping header.
	s.View.Entries = []Entry{{Role: "tool", Text: "a"}, {Role: "tool", Text: "b"}}
	blocks := s.sectionBlocks()
	var hits []BlockHit
	for _, block := range blocks {
		hits = append(hits, BlockHit{ID: block.ID, Rect: Rect{0, 0, 20, 1}})
	}
	s.Blocks.SetHits(hits)
	if !s.FocusBlockAt(1, 0) {
		t.Fatal("focus hit")
	}
	firstID, _ := s.Blocks.Focused()
	if firstID != blocks[1].ID {
		t.Fatal("newest hit not focused", firstID)
	}
	if toggled := s.ToggleBlockAt(2, 0); toggled == nil || *toggled {
		t.Fatal("hit toggle", toggled)
	}
	if s.FocusBlockAt(99, 99) {
		t.Fatal("outside focus")
	}
	s.Blocks.ClearOverrides()
	s.Blocks.ClearFocus()
}

func TestSideTurnDetachedFinishAndGoalTurns(t *testing.T) {
	now := time.Now()
	var s ClientState
	s.Preferences = DefaultPreferences()
	testutil.Check(t, s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"s","page_count":2,"page":{"index":1,"prompt_id":2}}}`), now))
	s.Goal = jsontext.Value(`{"status":"active"}`)
	turn := "auto-turn"
	result := stateEvent(t, &s, turn, protocol.TurnStartedEvent{}, now)
	if result.Terminal != nil || !s.Busy || s.Submissions != 1 || len(s.View.Entries) != 2 || s.View.Entries[0].Role != "user" || s.View.Entries[0].Text != "Continue your goal" || s.View.Entries[1].Role != "assistant" {
		t.Fatal("automatic goal turn", s.Submissions, s.View.Entries)
	}
	if !s.Activity.Started() || !sameTurn(s.ActiveTurn, turn) {
		t.Fatal("goal activity")
	}
	stateEvent(t, &s, turn, protocol.TextDeltaEvent{Text: "done"}, now)
	stateEvent(t, &s, turn, protocol.TurnFinishedEvent{Text: "done", Status: "completed"}, now)
	if s.Busy || s.Status != "completed" {
		t.Fatal("goal finish", s.Busy, s.Status)
	}
	// Resume flag opens a continuation page even with no recorded goal.
	s.Goal = nil
	s.GoalResumePage = true
	stateEvent(t, &s, "resume-turn", protocol.TurnStartedEvent{}, now)
	if s.GoalResumePage || !s.Busy || len(s.View.Entries) != 2 || s.View.Entries[0].Text != "Continue your goal" {
		t.Fatal("resume page turn", s.GoalResumePage, s.View.Entries)
	}
	// A scrolled reader keeps a selected page behind a self-started goal turn.
	s.Busy = false
	s.ActiveTurn = nil
	s.View.Entries = nil
	s.Pages = NewPager()
	s.Pages.Text = ptrString("page")
	s.Pages.Index = uintPointer(0)
	s.Pages.Total = 1
	s.Pages.FollowLatest = true
	s.Pages.Scroll = 2
	s.PageMaxScroll = 4
	s.Goal = jsontext.Value(`{"status":"active"}`)
	stateEvent(t, &s, "behind-turn", protocol.TurnStartedEvent{}, now)
	if s.Pages.FollowLatest || s.Submissions != 2 || len(s.View.Entries) != 1 || s.View.Entries[0].Role != "assistant" {
		t.Fatal("background goal turn disturbed page", s.Pages.FollowLatest, s.Submissions, s.View.Entries)
	}
	// Detached continuation stream clears its turn identity on finish without
	// ending the primary turn.
	var side ClientState
	side.Pages = NewPager()
	side.Busy = true
	side.ActiveTurn = ptrString("primary")
	if e := side.BeginSideTurn("side-session", "detached-turn"); e != nil {
		t.Fatal(e)
	}
	side.DetachedTurn = ptrString("detached-turn")
	stateEvent(t, &side, "detached-turn", protocol.TextDeltaEvent{Text: "side"}, now)
	stateEvent(t, &side, "detached-turn", protocol.TurnFinishedEvent{Text: "side", Status: "completed"}, now)
	if side.DetachedTurn != nil || side.SideTurn != nil || !side.Busy || !sameTurn(side.ActiveTurn, "primary") {
		t.Fatal("detached finish", side.DetachedTurn, side.SideTurn, side.Busy, side.ActiveTurn)
	}
	if side.Pages.Live == nil || !side.Pages.Live.Finished {
		t.Fatal("side stream not finished")
	}
}

func ptrString(value string) *string { return &value }

func TestHandleResultErrorsAndSnapshots(t *testing.T) {
	now := time.Now()
	var s ClientState
	s.Preferences = DefaultPreferences()
	if err := s.HandleResult(jsontext.Value(`{"error":{"message":"failed \u001b[31m"}}`), now); err != nil {
		t.Fatal(err)
	}
	if len(s.Notes) != 1 || strings.Contains(s.Notes[0], "\x1b") {
		t.Fatal(s.Notes)
	}
	if err := s.HandleResult(jsontext.Value(`{"result":{"version":1,"capabilities":["tools"],"state":{"session":"s","usage":{"input_tokens":5}}}}`), now); err != nil {
		t.Fatal(err)
	}
	if !s.Ready || !s.Supports("tools") || s.Status != "Ready" || s.InputTokens != 5 {
		t.Fatal("state response", s.Ready, s.Capabilities, s.Status, s.InputTokens)
	}
	// While busy, a /btw acknowledgement updates the snapshot but does not
	// replace the transcript or mark the turn ready.
	s.Busy = true
	s.Status = "Model running"
	s.View.Entries = []Entry{{Role: "assistant", Text: "streaming"}}
	if err := s.HandleResult(jsontext.Value(`{"result":{"session":"side","provider":"p","model":"m"}}`), now); err != nil {
		t.Fatal(err)
	}
	if s.Status != "Model running" || len(s.View.Entries) != 1 || s.Session() != "side" {
		t.Fatal("busy acknowledgement replaced view", s.Status, s.View.Entries, s.Session())
	}
	s.Snapshot["session"] = jsontext.Value(`"main"`)
	s.Busy = false
	s.Status = "Ready"
	if err := s.HandleResult(jsontext.Value(`{"result":{"session":"main","provider":"p2","model":"m2"}}`), now); err != nil {
		t.Fatal(err)
	}
	if s.Session() != "main" || stringValue(s.Snapshot["provider"]) != "p2" {
		t.Fatal("idle status snapshot", s.Session(), s.Snapshot)
	}
}

func TestAgentParsingAndSnapshotQuotaSelection(t *testing.T) {
	now := time.Now()
	var s ClientState
	s.Preferences = DefaultPreferences()
	raw := jsontext.Value(`{"version":1,"state":{"session":"s","provider":"p","account":"a1","delegation":{"agents":[{"id":"agent-1","task":"work","status":"running","started":4,"output":"out","error":"bad"}]},"skills":[],"usage":{}}}`)
	if err := s.AcceptResult(raw, now); err != nil {
		t.Fatal(err)
	}
	if len(s.Agents) != 1 || s.Agents[0].ID != "agent-1" || s.Agents[0].Task != "work" || s.Agents[0].Status != "running" || s.Agents[0].Started != 4 || s.Agents[0].Output != "out" || s.Agents[0].Error == nil || *s.Agents[0].Error != "bad" {
		t.Fatal(s.Agents)
	}
	// An empty agent list closes an open agent panel.
	s.ShowAgents = true
	stateEvent(t, &s, "", protocol.StateEvent{Snapshot: protocol.StateSnapshot{Extra: map[string]jsontext.Value{
		"session":    jsontext.Value(`"s"`),
		"delegation": jsontext.Value(`{"agents":[]}`),
	}}}, now)
	if s.ShowAgents || len(s.Agents) != 0 {
		t.Fatal("empty agents kept panel open", s.ShowAgents, s.Agents)
	}
}
