package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const (
	steeringByteLimit = 8192
	pasteByteLimit    = 1 << 20
	wheelRows         = 3
	pageRows          = 10
)

// app is the interactive chat client. Its methods run on one goroutine.
type app struct {
	state         *ClientState
	editor        *Editor
	completion    *Completion
	drafts        *DraftWriter
	connection    RequestSender
	canvas        Canvas
	frame         frameBuffer
	started       time.Time
	quit          QuitGuard
	cancel        CancelGuard
	replies       map[string]reply
	settingsAsked bool
	historyRead   bool
	queueMode     bool
	quota         quotaRoute
	proxy         proxyState
	settings      *settingsWindow
	permissions   *permissionsMenu
	startup       *startup
	goalSession   string
	replacement   string
	picker        *picker
	confirm       *confirmation
	help          *helpView
	ops           *opsPanel
	detail        *detailView
	panelPending  bool
	taskScroll    int
	login         *loginForm
	completing    *loginForm
	requested     string
	desktop       desktopRunner
	posted        chan func()
	// vim is nil when the composer uses the default keys.
	vim        *Vim
	session    string
	workspace  string
	savedDraft string
	debounce   DraftDebounce
	steers     uint64
	paste      *strings.Builder
	pressed    bool
	// attachments are the images of the next prompt.
	attachments []string
	read        desktopReader
	pasting     bool
	// size is the screen size of the last resize.
	size Rect
	// graphics is nil without native image support.
	graphics *kittyGraphics
	// goalsListed is true after the one read of goal names for completion.
	goalsListed bool
	// titled is the workspace of the terminal title.
	titled string
	// anchor is the start of a transcript drag.
	anchor *TranscriptPoint
	done   bool
}

func newApp(screen tcell.Screen, connection RequestSender, drafts *DraftWriter) *app {
	a := &app{
		state:      &ClientState{Preferences: DefaultPreferences()},
		editor:     &Editor{},
		completion: &Completion{},
		drafts:     drafts,
		connection: connection,
		canvas:     Canvas{screen},
		started:    time.Now(),
		desktop:    runDesktop,
		read:       readDesktop,
	}
	a.state.Images = &imageStore{later: a.later}
	return a
}

func (a *app) send(command protocol.Command) (string, error) {
	id, err := a.connection.Send(command)
	if err != nil {
		a.state.Note(err.Error(), time.Now())
	}
	return id, err
}

// server applies one message. An error ends the client.
func (a *app) server(message ServerMessage) error {
	now := time.Now()
	if message.Closed != "" {
		return errors.New(Sanitize(message.Closed))
	}
	if message.Diagnostic != "" {
		a.state.Note(strings.TrimSpace(message.Diagnostic), now)
		return nil
	}
	if message.Frame == nil {
		return nil
	}
	var frame map[string]jsontext.Value
	if json.Unmarshal(message.Frame, &frame) != nil {
		return errors.New("invalid JSON from server")
	}
	if stringValue(frame["method"]) == "install_progress" {
		a.installNotification(frame["params"])
	} else if stringValue(frame["method"]) == "login" {
		if a.completing != nil && a.picker != nil && a.picker.kind == pickerWaiting {
			a.login, a.picker = a.completing, nil
		}
		a.completing = nil
		a.loginNotification(frame["params"])
	} else if stringValue(frame["method"]) == "event" {
		var event protocol.Event
		if json.Unmarshal(frame["params"], &event) != nil {
			return errors.New("invalid server event")
		}
		if _, err := a.state.ApplyEvent(event, now); err != nil {
			return err
		}
		a.observePanels(event)
		if _, ok := event.Kind.(protocol.AccountsStateEvent); ok {
			a.refreshAccounts()
			if a.settings != nil {
				a.settings.usageLoaded, a.settings.usageRequested = false, false
				a.reloadSettings(false)
			}
		}
	} else if !a.answer(frame) {
		if err := a.state.HandleResult(message.Frame, now); err != nil {
			return err
		}
	}
	if a.state.Reinitialize && !a.state.Ready {
		a.state.Reinitialize = false
		if _, err := a.send(protocol.InitializeCommand{Version: protocol.Version}); err != nil {
			return err
		}
	}
	a.syncSession()
	if a.state.Ready && !a.settingsAsked {
		a.settingsAsked = true
		a.request(protocol.GetSettingsCommand{}, func(_ map[string]jsontext.Value, result jsontext.Value, failure string) {
			if failure != "" {
				a.note(failure)
				return
			}
			a.applySettings(result)
		})
	}
	a.background()
	return nil
}

func (a *app) applySettings(result jsontext.Value) {
	if theme, selected := a.state.Preferences.Read(result); selected {
		SetActiveTheme(&theme)
	}
	switch {
	case !a.state.Preferences.Vim:
		a.vim = nil
	case a.vim == nil:
		a.vim = &Vim{}
	}
}

// vimKey gives Vim the first look at a composer key.
func (a *app) vimKey(key Key) bool {
	s := a.state
	if a.vim == nil || a.menuOpen() || s.Approval != nil || s.Question != nil || s.TranscriptFocused ||
		a.completion.IsOpen() && key.Code != KeyEsc {
		return false
	}
	if s.ComposerArea != nil {
		a.vim.SetComposerWidth(s.ComposerArea.Width)
	}
	handled := a.vim.KeyWithCancel(key, a.editor, &a.cancel)
	recalled := a.vim.TakeHistoryRecall()
	if text, ok := a.vim.TakeClipboardYank(); ok {
		a.canvas.Screen.SetClipboard([]byte(text))
	}
	if notice, ok := a.vim.TakeNotice(); ok {
		s.Note(notice, time.Now())
	}
	if !handled {
		return false
	}
	// A history recall must not reopen the command menu on its own.
	if key.Code == KeyEsc || recalled {
		a.completion.Dismiss(a.editor)
	}
	s.ComposerManualScroll = nil
	a.cancel.Reset()
	s.CancelPrompt = false
	return true
}

// syncSession loads the history and draft of the current session and workspace.
func (a *app) syncSession() {
	if a.drafts == nil {
		return
	}
	if session := a.state.Session(); session != a.session {
		a.session = session
		a.editor.LoadHistory(a.drafts.SelectSession(session))
	}
	workspace, ok := snapshotString(a.state.Snapshot["workspace"])
	if ok && workspace != a.workspace {
		a.workspace = workspace
		if draft := a.drafts.SetWorkspace(workspace); draft != "" && a.editor.Text() == "" {
			a.editor.RestoreDraft(draft)
			a.savedDraft = draft
		}
	}
}

// saveDraft writes a changed draft after a short pause in typing.
func (a *app) saveDraft(now time.Time) {
	if a.drafts == nil {
		return
	}
	text := a.editor.ExpandedText()
	if deadline := a.debounce.Deadline(text, a.savedDraft, now); deadline != nil && !now.Before(*deadline) {
		a.savedDraft = text
		a.debounce.Reset()
		if err := a.drafts.SaveDraft(text); err != nil {
			a.state.Note(err.Error(), now)
		}
	}
}

// keyFromEvent maps a terminal key to the client key model.
func keyFromEvent(event *tcell.EventKey) (Key, bool) {
	var mods KeyModifier
	for _, pair := range []struct {
		from tcell.ModMask
		to   KeyModifier
	}{{tcell.ModShift, KeyModShift}, {tcell.ModCtrl, KeyModCtrl}, {tcell.ModAlt, KeyModAlt}, {tcell.ModMeta, KeyModMeta}} {
		if event.Modifiers()&pair.from != 0 {
			mods |= pair.to
		}
	}
	named := map[tcell.Key]KeyCode{
		tcell.KeyUp: KeyUp, tcell.KeyDown: KeyDown, tcell.KeyLeft: KeyLeft, tcell.KeyRight: KeyRight,
		tcell.KeyHome: KeyHome, tcell.KeyEnd: KeyEnd, tcell.KeyPgUp: KeyPageUp, tcell.KeyPgDn: KeyPageDown,
		tcell.KeyDelete: KeyDelete, tcell.KeyBackspace: KeyBackspace, tcell.KeyBackspace2: KeyBackspace,
		tcell.KeyTab: KeyTab, tcell.KeyBacktab: KeyBackTab, tcell.KeyEnter: KeyEnter, tcell.KeyEsc: KeyEsc,
	}
	var key Key
	switch code := event.Key(); {
	case code == tcell.KeyRune:
		key = CharKey(event.Rune(), mods)
	case named[code] != KeyNone:
		// A terminal reports these without a Control press.
		if code == tcell.KeyTab || code == tcell.KeyEnter || code == tcell.KeyEsc {
			mods &^= KeyModCtrl
		}
		key = NamedKey(named[code], mods)
	case code >= tcell.KeyCtrlA && code <= tcell.KeyCtrlZ:
		key = CharKey('a'+rune(code-tcell.KeyCtrlA), mods|KeyModCtrl)
	case code > 0 && code <= 26:
		key = CharKey('a'+rune(code-1), mods|KeyModCtrl)
	default:
		return Key{}, false
	}
	key.Shift = key.Shift || mods&KeyModShift != 0
	return key, true
}

// event handles one terminal event and reports whether the frame can change.
func (a *app) event(event tcell.Event) bool {
	switch event := event.(type) {
	case *tcell.EventResize:
		a.frame.invalidate()
		// A resize drops the images of the terminal. A notification without a
		// new size must keep them, so it does not repaint the screen.
		width, height := a.canvas.Screen.Size()
		if size := (Rect{Width: width, Height: height}); size != a.size {
			a.size = size
			a.clearImages()
			a.canvas.Screen.Sync()
		}
	case *tcell.EventPaste:
		if event.Start() {
			a.paste = &strings.Builder{}
		} else if a.paste != nil {
			text := a.paste.String()
			a.paste = nil
			a.pasted(text)
			a.syncAttachments()
		}
	case *tcell.EventKey:
		key, ok := keyFromEvent(event)
		if !ok {
			return false
		}
		// Login and settings windows can hold secrets.
		if a.login == nil && a.settings == nil {
			traceKey(key)
		}
		if a.paste != nil {
			a.collectPaste(key)
			return true
		}
		chat := !a.menuOpen() && a.state.Question == nil
		a.key(key)
		// A deleted marker detaches its image.
		if chat && !a.menuOpen() {
			a.syncAttachments()
		}
		a.refreshCompletion()
	case *tcell.EventMouse:
		if !a.mouse(event) {
			return false
		}
		a.refreshCompletion()
	}
	return true
}

func (a *app) collectPaste(key Key) {
	var c rune
	switch {
	case key.Code == KeyEnter || key.IsChar('j') && key.Ctrl():
		c = '\n'
	case key.Code == KeyTab:
		c = '\t'
	case key.Code == KeyChar && !key.Ctrl() && (!unicode.IsControl(key.Rune) || key.Rune == '\n'):
		c = key.Rune
	default:
		return
	}
	if a.paste.Len() < pasteByteLimit {
		a.paste.WriteRune(c)
	}
}

func (a *app) pasted(text string) {
	switch {
	case a.state.Approval != nil:
	case a.confirm != nil, a.help != nil, a.ops != nil, a.detail != nil, a.tasksOpen(), a.state.ProxyStatus != nil:
	case a.login != nil:
		a.loginPaste(text)
	case a.permissions != nil:
		a.permissions.paste(text)
	case a.settings != nil && a.picker == nil:
		a.settings.paste(text)
	case a.picker != nil:
		// A menu without a text field would drop the text, so paste searches.
		if a.picker.kind != pickerModelInput {
			a.picker.searching = true
		}
		a.picker.insert(text)
	case a.state.Question != nil:
		a.state.Question.Paste(text)
	default:
		a.pasteIntoComposer(text)
		a.refreshCompletion()
	}
}

func (a *app) refreshCompletion() {
	if a.state.Ready && strings.HasPrefix(a.editor.Text(), "/goal ") {
		a.listGoals()
	}
	a.completion.RefreshForState(a.editor, a.state.Approval == nil && a.state.Question == nil, a.state)
}

func (a *app) now() uint64 { return uint64(time.Since(a.started).Milliseconds()) }

func (a *app) cancelTurn() {
	if _, err := a.send(protocol.CancelCommand{}); err == nil {
		// A cancelled turn must not start the queued follow-ups.
		a.state.Queued = nil
		a.state.RequestCancellation()
	}
}

func (a *app) key(key Key) {
	s := a.state
	control := key.Ctrl()
	ctrlC := control && key.IsChar('c')
	if !ctrlC || s.CanCancel() || a.editor.Text() != "" {
		a.quit.Reset()
	}
	if s.Approval == nil && a.selectionKey(key) {
		return
	}
	if pasteShortcut(key) && a.pasteClipboard() {
		return
	}
	if a.vimKey(key) {
		return
	}
	if control && key.IsChar('d') && a.editor.Text() == "" {
		a.done = true
		return
	}
	if s.Approval != nil {
		a.approvalKey(key)
		return
	}
	if a.menuOpen() {
		a.menuKey(key)
		return
	}
	if s.Question != nil {
		if command, ok := s.Question.Key(key); ok {
			_, _ = a.send(command) // send shows a failure as a notice.
		}
		return
	}
	s.ComposerManualScroll = nil
	// Some terminals report Shift+Tab as a shifted Tab.
	if key.Code == KeyBackTab || key.Code == KeyTab && key.Shift {
		if err := a.command("/thinking"); err != nil && !errors.Is(err, errRefused) {
			a.noteError(err)
		}
		return
	}
	multilineArrow := a.editor.Multiline() && !a.completion.IsOpen() && (key.Code == KeyUp || key.Code == KeyDown)
	if !multilineArrow && a.completion.HandleKey(key, a.editor) {
		return
	}
	if ctrlC {
		a.interrupt()
		return
	}
	if key.Code == KeyEsc {
		if s.ComposerEscape(&a.cancel, a.now()) {
			a.cancelTurn()
		}
		return
	}
	a.cancel.Reset()
	if control && key.IsChar('t') {
		if s.Tasks == nil {
			a.note("No task board is available for this launch")
		} else {
			s.ShowTasks, a.taskScroll = true, 0
		}
		return
	}
	if control && key.IsChar('s') {
		if FavoriteToggle(key) {
			a.toggleFavorite()
		}
		return
	}
	if control && key.IsChar('g') {
		if err := a.tree(false); err != nil && !errors.Is(err, errRefused) {
			a.noteError(err)
		}
		return
	}
	if key.Code == KeyUp && key.Alt() {
		a.recallQueued()
		return
	}
	if !a.pageKey(key) && !a.transcriptKey(key) {
		a.editorKey(key)
	}
}

func (a *app) interrupt() {
	switch {
	case a.state.CanCancel():
		a.cancelTurn()
		a.cancel.Reset()
	case a.editor.Text() != "":
		a.editor.Clear()
	default:
		action := a.quit.Press(a.now())
		if action.Quit {
			a.done = true
		} else {
			a.state.Note(action.Note(), time.Now())
		}
	}
}

func (a *app) approvalKey(key Key) {
	s := a.state
	var allow, remember, decided bool
	switch {
	case key.Code == KeyEsc || key.Ctrl() && (key.IsChar('n') || key.IsChar('c')):
		decided = true
	case key.Code == KeyUp || key.Code == KeyLeft:
		s.ApprovalCursor = max(0, s.ApprovalCursor-1)
	case key.Code == KeyDown || key.Code == KeyRight || key.Code == KeyTab:
		s.ApprovalCursor = min(len(ApprovalChoices)-1, s.ApprovalCursor+1)
	case key.Code == KeyEnter:
		allow, remember = ApprovalDecision(s.ApprovalCursor)
		decided = true
	case key.Ctrl() && (key.IsChar('a') || key.IsChar('A')):
		allow, remember, decided = true, true, true
	case key.Ctrl() && (key.IsChar('y') || key.IsChar('Y')):
		allow, remember, decided = true, key.IsChar('Y') || key.Shift, true
	}
	if decided {
		a.decide(allow, remember)
	}
}

// decide answers the open approval. A failed send keeps the request open.
func (a *app) decide(allow, remember bool) {
	request := a.state.Approval
	_, err := a.send(protocol.ApproveToolCommand{
		Session: request.Session, ID: request.ID, Digest: request.Digest, Allow: allow, Remember: remember,
	})
	if err == nil {
		a.state.Approval = nil
	}
}

func (a *app) transcriptKey(key Key) bool {
	s := a.state
	control, alt := key.Ctrl(), key.Alt()
	switch {
	case key.Code == KeyPageUp:
		s.ScrollUp(pageRows)
	case key.Code == KeyPageDown:
		s.ScrollDown(pageRows)
	case control && (key.IsChar('O') || key.IsChar('o') && key.Shift):
		if !s.ToggleLastBlock() {
			s.Note("No tool block is available to toggle.", time.Now())
		}
	case control && !alt && key.IsChar('o'):
		if s.ToggleFocusedBlock() == nil {
			s.ToggleAllBlocks()
		}
	default:
		return false
	}
	return true
}

func (a *app) editorKey(key Key) {
	e := a.editor
	control, alt, shift := key.Ctrl(), key.Alt(), key.Shift
	width := 0
	if a.state.ComposerArea != nil {
		width = a.state.ComposerArea.Width
	}
	history := func(move func(bool)) {
		before := e.Text()
		move(false)
		if e.Text() != before {
			a.completion.Dismiss(e)
		}
	}
	switch key.Code {
	case KeyEnter:
		switch {
		case shift:
			e.Insert('\n')
		case alt && a.state.Busy:
			// Alt+Enter steers once and keeps the send mode.
			queue := a.queueMode
			a.queueMode = false
			a.submit()
			a.queueMode = queue
		default:
			a.submit()
		}
	case KeyBackspace:
		if alt || control {
			e.KillWordLeft()
		} else {
			e.Backspace()
		}
	case KeyDelete:
		if control {
			e.KillWordRight()
		} else {
			e.Delete()
		}
	case KeyHome:
		switch {
		case control || alt:
			e.BufferStart(shift)
		case width > 0:
			e.HomeVisual(width, shift)
		default:
			e.Home(shift)
		}
	case KeyEnd:
		switch {
		case control || alt:
			e.BufferEnd(shift)
		case width > 0:
			e.EndVisual(width, shift)
		default:
			e.End(shift)
		}
	case KeyLeft:
		if control && !shift {
			e.WordLeft(false)
		} else {
			e.Left(shift)
		}
	case KeyRight:
		if control && !shift {
			e.WordRight(false)
		} else {
			e.Right(shift)
		}
	case KeyUp:
		if shift {
			e.Up(true)
		} else {
			history(e.Up)
		}
	case KeyDown:
		if shift {
			e.Down(true)
		} else {
			history(e.Down)
		}
	case KeyTab:
		if completed, ok := TabCompletion(e.Text()); ok && strings.HasPrefix(e.Text(), "/") {
			e.ReplaceRange(0, len([]rune(e.Text())), completed)
		} else {
			e.Insert('\t')
		}
	case KeyChar:
		if control {
			a.controlKey(key)
			return
		}
		if alt {
			switch key.Rune {
			case 'b':
				e.WordLeft(false)
				return
			case 'f':
				e.WordRight(false)
				return
			case 'd':
				e.KillWordRight()
				return
			}
		}
		e.Insert(key.Rune)
	}
}

func (a *app) controlKey(key Key) {
	e := a.editor
	shift := key.Shift
	switch unicode.ToLower(key.Rune) {
	case 'j':
		if shift {
			e.Down(true)
		} else {
			e.Insert('\n')
		}
	case 'h':
		if shift {
			e.Left(true)
		}
	case 'k':
		if shift {
			e.Up(true)
		} else {
			e.KillToLineEnd()
		}
	case 'l':
		if shift {
			e.Right(true)
		}
	case 'a':
		e.SelectAll()
	case 'b':
		e.Left(false)
	case 'f':
		e.Right(false)
	case 'e':
		e.End(false)
	case 'd':
		e.Delete()
	case 'w':
		e.KillWordLeft()
	case 'u':
		e.KillToLineStart()
	case 'y':
		// A selection goes to the clipboard. Without one, the key keeps its
		// readline role.
		if text := a.composerSelection(); text != "" {
			a.copySelection(text)
		} else {
			e.Yank()
		}
	case 'z':
		if shift {
			e.Redo()
		} else {
			e.Undo()
		}
	}
}

// submit sends the draft. A refused draft stays in the composer.
func (a *app) submit() {
	s := a.state
	a.completion.Dismiss(a.editor)
	text := a.editor.ExpandedText()
	trimmed := strings.TrimSpace(text)
	if trimmed == "" {
		return
	}
	if !s.Ready {
		a.note("Wait for server initialization. Input was retained.")
		return
	}
	if err := a.accept(text, trimmed); err != nil {
		if !errors.Is(err, errRefused) {
			a.noteError(err)
		}
		return
	}
	a.editor.Remember()
	a.editor.Clear()
	if a.replacement != "" {
		a.editor.RestoreDraft(a.replacement)
		a.replacement = ""
	}
	if a.vim != nil {
		a.vim = &Vim{}
	}
	s.TranscriptScroll = 0
	s.ScrollPageBottom()
	if a.drafts != nil {
		a.drafts.Remember(text)
		a.savedDraft = ""
		a.debounce.Reset()
		if err := a.drafts.ClearDraft(); err != nil {
			a.note(err.Error())
		}
	}
}

func (a *app) recallQueued() {
	queued, ok := a.state.RecallQueued()
	if !ok {
		a.note("No queued messages to recall.")
		return
	}
	// The draft waits in the queue while the recalled message is edited.
	if current := a.editor.ExpandedText(); strings.TrimSpace(current) != "" || len(a.attachments) > 0 {
		a.state.Queued = append(a.state.Queued, NewQueuedPrompt(current, a.attachments))
	}
	a.attachments = queued.Attachments
	a.editor.RestoreDraft(queued.Text)
	a.note("Recalled queued message for editing. Send it when ready.")
	a.completion.Dismiss(a.editor)
}

func (a *app) steer(text string) bool {
	s := a.state
	note := func(message string) bool {
		s.Note(message, time.Now())
		return false
	}
	switch {
	case len(text) > steeringByteLimit:
		return note(fmt.Sprintf("Steering messages are limited to %d bytes. Input was retained.", steeringByteLimit))
	case s.Session() == "":
		return note("Session is not ready for steering.")
	case s.ActiveTurn == nil:
		return note("Wait for the active turn to start, then press Enter to steer.")
	}
	a.steers++
	id := fmt.Sprintf("steer-%x", a.steers)
	if !a.request(protocol.SteerCommand{SteeringInput: protocol.SteeringInput{
		Session: s.Session(), TurnID: *s.ActiveTurn, ID: id, Text: text,
	}}, a.steerReply) {
		return false
	}
	s.SteeringSent(id, text)
	return true
}

func (a *app) draw() {
	s := a.state
	theme := CurrentTheme(s.Preferences.Colors)
	now := time.Now()
	shown := a.canvas
	a.frame.begin(shown.Screen)
	a.canvas = Canvas{&a.frame}
	defer func() { a.canvas = shown }()
	screen := a.canvas.Bounds()
	a.canvas.Screen.HideCursor()
	a.canvas.Clear(screen, theme.Canvas())
	popup := 0
	if a.completion.IsOpen() {
		popup = a.completion.PopupHeight()
	}
	plan := PlanLayout(s, a.editor, ChromeInput{Chat: true, PopupHeight: popup, Attachments: len(a.attachments) > 0}, screen)
	var panels []Rect
	popupArea := PopupRect(screen, plan.Composer, popup)
	if popup > 0 {
		panels = append(panels, popupArea)
	}
	if plan.Header.Height > 0 {
		a.canvas.Clear(plan.Header, theme.Style(TokenText).Background(theme.Color(TokenSurfaceRaised)))
		a.canvas.drawPatched(plan.Header.X, plan.Header.Y, plan.Header.Width, HeaderLineAt(s.Pages, theme, plan.Header.Width))
	}
	if rect, ok := a.menuRect(screen); ok {
		panels = append(panels, rect)
	}
	transcript := paneBorder(a.canvas, plan.Transcript, s.TranscriptFocused, theme)
	if s.pageSelected() || len(s.View.Entries) > 0 || len(s.pager().Sections) > 0 {
		s.DrawTranscript(a.canvas, TranscriptFrame{Area: transcript, Panels: panels, Native: a.graphics != nil}, theme)
		// A reader who scrolled back stays on the same rows as output arrives.
		s.HoldTranscriptPosition()
	} else {
		a.drawGreeter(transcript, panels, theme)
	}
	s.DrawScrollHint(a.canvas, transcript, theme, panels)
	a.paintSelection(theme)
	if plan.Preview.Height > 0 {
		a.drawPendingImage(plan.Preview, theme)
	}
	s.DrawQueue(a.canvas, plan.Queue, theme)
	s.DrawStatusStrip(a.canvas, plan.Status, theme, now)
	s.QuestionArea, s.ComposerArea = nil, nil
	if s.Question != nil {
		area := plan.Composer
		s.QuestionArea = &area
		s.Question.Draw(a.canvas, area, theme)
	} else if plan.Composer.Height > 0 && !a.composerHidden() {
		s.DrawComposer(a.canvas, a.editor, a.vim, plan.Composer, theme)
	}
	for index, row := range StyledFooterRows(s, plan.Footer.Width, now) {
		if index >= plan.Footer.Height {
			break
		}
		line := ViewLine{}
		for _, piece := range row.pieces {
			line = append(line, ViewSpan{piece.text, theme.Style(piece.token)})
		}
		a.canvas.drawPatched(plan.Footer.X, plan.Footer.Y+index, plan.Footer.Width, line)
	}
	if plan.Hint.Height > 0 {
		hint := fitText(a.hint(), plan.Hint.Width)
		a.canvas.drawPatched(plan.Hint.X, plan.Hint.Y, plan.Hint.Width, PlainViewLine(hint, theme.Style(TokenMuted)))
	}
	if popup > 0 {
		DrawCompletion(a.canvas, a.completion, popupArea, s.Preferences.Colors)
	}
	switch {
	case a.vim == nil:
		a.canvas.Screen.SetCursorStyle(tcell.CursorStyleDefault)
	case a.vim.Mode() == VimInsert:
		a.canvas.Screen.SetCursorStyle(tcell.CursorStyleSteadyBar)
	default:
		a.canvas.Screen.SetCursorStyle(tcell.CursorStyleSteadyBlock)
	}
	switch {
	case a.confirm != nil:
	case a.state.ProxyStatus != nil:
		a.drawProxy(proxyRect(screen), theme)
	case a.detail != nil:
		a.drawDetail(screen, theme)
	case a.ops != nil:
		a.drawOps(screen, theme)
	case a.tasksOpen():
		a.drawTasks(screen, theme)
	}
	if a.settings != nil {
		a.drawSettings(screen, theme)
	}
	if a.permissions != nil {
		a.drawPermissions(screen, theme)
	}
	a.drawMenu(screen, theme)
	if a.login != nil && a.confirm == nil {
		a.drawLogin(screen, theme)
	}
	if a.help != nil {
		a.drawHelp(screen, theme)
	}
	s.DrawApproval(a.canvas, screen, theme)
	if s.Approval != nil {
		a.canvas.Screen.HideCursor()
	}
	a.paintScreenSelection(theme)
	a.present()
}

func (a *app) menuOpen() bool {
	return a.help != nil || a.picker != nil || a.confirm != nil || a.login != nil || a.ops != nil || a.detail != nil || a.tasksOpen() || a.state.ProxyStatus != nil || a.settings != nil || a.permissions != nil
}

func (a *app) panelMouse(buttons tcell.ButtonMask, click bool, x, y int) {
	delta := 0
	switch buttons {
	case tcell.WheelUp:
		delta = -3
	case tcell.WheelDown:
		delta = 3
	}
	switch panel := a.ops; {
	case a.permissions != nil:
		a.permissionsMouse(x, y, delta, click)
	case a.settings != nil && a.picker == nil:
		if delta != 0 {
			a.settings.wheel(delta / 3)
		} else if click {
			a.runSettings(a.settings.click(x, y))
		}
	case a.help != nil:
		a.help.scroll = min(max(0, a.help.scroll+delta), a.help.bottom)
	case a.state.ProxyStatus != nil:
		a.state.ProxyScroll = uint16(max(0, int(a.state.ProxyScroll)+delta))
	case a.detail != nil:
		a.detail.move(delta)
	case panel == nil:
	case delta != 0:
		panel.move(delta)
	case click && x >= panel.area.X && x < panel.area.X+panel.area.Width:
		if index, ok := panel.hits[y]; ok {
			panel.selected = index
			// A click on an agent opens it. A click on a job selects it.
			if panel.kind == opsAgents {
				a.openSelected()
			}
		}
	}
}

// composerHidden reports a menu or window that takes the input.
func (a *app) composerHidden() bool {
	return a.login != nil || a.permissions != nil || a.settings != nil || a.picker != nil && a.picker.kind != pickerWaiting
}

// hint names the keys that act now.
func (a *app) hint() string {
	hint := a.modeHint()
	if !a.menuOpen() && len(a.state.Queued) > 0 {
		hint = strings.Replace(hint, "Ctrl+O details", "Alt+Up edit queue · Ctrl+O details", 1)
	}
	return hint
}

func questionHint(form *QuestionForm) string {
	controls := []string{"↑↓ select"}
	if form.Question.Multiple {
		controls = append(controls, "Space toggle")
	}
	controls = append(controls, "Enter answer")
	if form.Question.AllowCustom {
		controls = append(controls, "Tab/Enter custom")
	}
	return strings.Join(append(controls, "Esc cancel"), " · ")
}

func (a *app) modeHint() string {
	s := a.state
	switch {
	case a.login != nil && a.login.url != "":
		return "O open · X copy · Esc cancel"
	case a.login != nil && a.login.endpoint != nil:
		return "Tab move · Enter next/save · Esc cancel"
	case a.login != nil:
		return "Input hidden · Enter submit · Esc cancel"
	case a.picker != nil && a.picker.kind == pickerWaiting:
		return "Esc cancel"
	case a.picker != nil && a.picker.kind == pickerModelInput:
		return "Enter save · Esc back"
	case a.picker != nil:
		return "↑↓ move · Enter select · Esc back"
	case a.settings != nil:
		return ""
	case s.Question != nil && s.Question.IsPending():
		return "Waiting for answer confirmation"
	case s.Question != nil && s.Question.IsEditing():
		return "Enter answer · ↑↓ back · Esc back"
	case s.Question != nil:
		return questionHint(s.Question)
	case s.TranscriptScroll > 0:
		return "PgDn latest · typing resumes · Ctrl+O details"
	case s.Busy:
		send := "send: steer"
		if a.queueMode {
			send = "send: queue"
		}
		return "Esc cancel · " + send + " · Alt+Enter steer · Ctrl+O details"
	case !s.Ready && s.Status != "":
		return s.Status
	}
	return "Enter send · Shift+Enter newline · / commands · Ctrl+O details"
}

// present shows the frame with its native images. A panel hides all images,
// because they cover the text below them.
func (a *app) present() {
	screen := a.canvas.Screen
	if a.graphics == nil {
		screen.Show()
		return
	}
	images := a.state.NativeImages
	if a.menuOpen() || a.state.Approval != nil || a.state.Question != nil {
		images = nil
	}
	// Virtual images must exist before their cells. Others go over the frame.
	if a.graphics.tmux {
		a.imageError(a.graphics.show(images))
		a.graphics.stamp(a.canvas)
		screen.Show()
		return
	}
	screen.Show()
	a.imageError(a.graphics.show(images))
}

func (a *app) clearImages() {
	if a.graphics != nil {
		a.imageError(a.graphics.clear())
	}
}

func (a *app) imageError(err error) {
	if err != nil {
		a.note("Terminal images failed: " + err.Error())
		a.graphics, a.state.Images.native = nil, false
	}
}

// drawGreeter shows the greeting of a session without a conversation.
func (a *app) drawGreeter(area Rect, panels []Rect, theme Theme) {
	s := a.state
	logo := NativeGreetingLogoWithTheme(area, s, theme)
	native := a.graphics != nil && logo != nil &&
		!slices.ContainsFunc(panels, func(panel Rect) bool { return overlapsRect(*logo, panel) })
	s.TranscriptArea, s.LinkHits, s.NativeImages = nil, nil, nil
	s.Blocks.SetHits(nil)
	image := DrawGreetingWithGraphicsTheme(a.canvas, area, s, native, theme)
	if native && image != nil {
		s.NativeImages = []NativeImage{{Key: greetingImageKey, Area: *image, Width: 144, Height: 140, RGBA: greetingKittyPixels}}
	}
}
