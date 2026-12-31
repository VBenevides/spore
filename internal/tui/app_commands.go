package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	queuedLimit     = 8
	execByteLimit   = 16384
	branchNameLimit = 80
	pageChunkBytes  = 24000
	profileRowChars = 40
	profileNoteRows = 3
)

// reply handles the response of one request. It runs on the app goroutine.
type reply func(value map[string]jsontext.Value, result jsontext.Value, failure string)

// request sends a command and keeps the handler of its response.
func (a *app) request(command protocol.Command, handle reply) bool {
	id, err := a.send(command)
	if err != nil {
		return false
	}
	if a.replies == nil {
		a.replies = map[string]reply{}
	}
	a.replies[id] = handle
	a.requested = id
	return true
}

// answer runs the handler of a response. It reports whether one was waiting.
func (a *app) answer(frame map[string]jsontext.Value) bool {
	id := stringValue(frame["id"])
	handle, ok := a.replies[id]
	if !ok {
		return false
	}
	delete(a.replies, id)
	failure := ""
	if raw := frame["error"]; raw != nil {
		object, _ := snapshotObject(raw)
		failure = sentence(Sanitize(stringValue(object["message"])))
		if failure == "" {
			failure = "The server refused the request."
		}
	}
	handle(jsonObject(frame["result"]), frame["result"], failure)
	return true
}

func (a *app) note(text string) { a.state.Note(text, time.Now()) }

// noteError shows a client error as a notice.
func (a *app) noteError(err error) { a.note(sentence(err.Error())) }

// sentence turns an error string, which is lowercase and unpunctuated, into
// notice prose. A leading identifier keeps its case, and a usage line takes no
// period.
func sentence(text string) string {
	if text == "" {
		return ""
	}
	if word, _, _ := strings.Cut(text, " "); !strings.ContainsAny(word, "._/") {
		first, size := utf8.DecodeRuneInString(text)
		text = string(unicode.ToUpper(first)) + text[size:]
	}
	if strings.HasPrefix(text, "Usage:") || strings.ContainsRune(".!?:", rune(text[len(text)-1])) {
		return text
	}
	return text + "."
}

func boolValue(raw jsontext.Value) bool { return raw.Kind() == 't' }

// noteReply reports a failure as a notice and passes a success to show.
func (a *app) noteReply(show func(value map[string]jsontext.Value)) reply {
	return func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		switch {
		case failure != "":
			a.note(failure)
		case boolValue(value["deferred"]):
			// The running turn keeps its settings, so the footer must not
			// claim the change yet.
			a.state.CommandNote("Saved. The change applies when the current turn ends.")
		default:
			show(value)
		}
	}
}

// turnReply follows a request that starts a turn. A refused request restores
// the draft and ends a busy state that only the client owns.
func (a *app) turnReply(draft string) reply {
	return func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		s := a.state
		if failure != "" {
			a.note(failure)
			s.Pages.ClearPendingDetached()
			if s.Busy && s.ActiveTurn == nil {
				s.Busy = false
				s.Status = "Ready"
			}
			if a.editor.Text() == "" {
				a.editor.RestoreDraft(draft)
			}
			return
		}
		a.turnIdentity(value)
		if err := s.AcceptResult(result, time.Now()); err != nil {
			a.noteError(err)
		}
	}
}

// turnIdentity records which turn and session a turn request started.
func (a *app) turnIdentity(value map[string]jsontext.Value) {
	s := a.state
	detached := boolValue(value["detached"])
	session, turn := stringValue(value["session"]), stringValue(value["turn_id"])
	if detached && session != "" {
		s.pager().Detach(session)
		s.SaveDetachedPages()
	} else {
		s.pager().ClearPendingDetached()
	}
	if detached && session != "" && turn != "" {
		s.DetachedTurn = &turn
		s.pager().BeginStream(session, turn)
	}
	switch {
	case turn == "":
	case s.ActiveTurn == nil:
		s.ActiveTurn = &turn
	case detached:
		s.SideTurn = &turn
	}
}

// openAccounts shows the accounts of one provider.
func (a *app) openAccounts(provider string) error {
	return a.openMenu(protocol.ListAccountsCommand{Provider: &provider}, func(value map[string]jsontext.Value) (*picker, string) {
		if accounts, ok := parseAccounts(value["accounts"]); ok {
			a.state.Accounts = accounts
		}
		return a.accountMenu(provider, ""), ""
	})
}

// readPage asks for one interaction page. A reply that predates a later
// submission is dropped, because the live transcript is newer.
func (a *app) readPage(command protocol.ReadInteractionCommand, latest bool) {
	a.loadPage(command, latest, command.Session)
}

// loadPage shows the page that a history request returns.
func (a *app) loadPage(command protocol.Command, latest bool, session *string) {
	s := a.state
	submission := s.Submissions
	a.request(command, func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		switch {
		case submission != s.Submissions:
			s.pager().TopPending = false
		case failure != "":
			s.pager().TopPending = false
			a.note(failure)
		default:
			if err := s.LoadPage(result, latest, session); err != nil {
				a.noteError(err)
				return
			}
			s.AttachLiveExecs()
			s.AttachLiveCommands()
			if notice := stringValue(value["notice"]); notice != "" {
				a.note(notice)
			}
		}
	})
}

// background sends the requests that follow from the current state.
func (a *app) background() {
	s := a.state
	a.refreshDetail(time.Now())
	if a.startup != nil {
		if a.startup.warn(time.Now()) && !s.Ready {
			a.note(slowStartupMessage)
		}
		if s.Ready {
			a.startup.finish(startupReady, s.Snapshot["startup_steps"])
		}
	}
	if !s.Ready {
		return
	}
	a.syncTitle()
	a.syncGoal()
	// A window under a menu loads after the menu closes.
	if w := a.settings; w != nil && w.unloaded && a.login == nil && a.picker == nil && a.permissions == nil {
		w.unloaded = !a.request(protocol.GetSettingsCommand{}, a.settingsReply(w))
	}
	a.refreshQuota(time.Now())
	a.pollProxy(time.Now())
	page := s.pager()
	messages, _ := snapshotArray(s.Snapshot["messages"])
	if !s.Busy && !a.historyRead && page.FollowLatest && len(messages) > 0 {
		a.historyRead = true
		a.readPage(protocol.ReadInteractionCommand{Tail: true}, true)
	}
	if target := page.TakeDetachedRead(); target != nil {
		index, session := target.Index, target.Session
		a.readPage(protocol.ReadInteractionCommand{Index: &index, Tail: true, Session: &session}, false)
	}
	if !s.Busy && len(a.replies) == 0 && len(s.Queued) > 0 {
		queued := s.Queued[0]
		s.Queued = s.Queued[1:]
		if !a.prompt(queued.Text, queued.Attachments) {
			s.Queued = append([]QueuedPrompt{queued}, s.Queued...)
		}
	}
}

// pageKey handles the keys that move between pages and page chunks.
func (a *app) pageKey(key Key) bool {
	s := a.state
	page := s.pager()
	control, alt := key.Ctrl(), key.Alt()
	plain := control && !alt && !key.Shift
	current := func(offset uint, tail, latest bool) {
		a.readPage(protocol.ReadInteractionCommand{Index: page.Index, Offset: offset, Tail: tail, Session: page.Session}, latest)
	}
	switch {
	case plain && key.Code == KeyHome:
		// A long page is read from its tail, so load its head first.
		if s.pageSelected() && page.Offset > 0 && page.Index != nil {
			page.TopPending = true
			current(0, false, page.FollowLatest)
		} else {
			s.ScrollPageTop()
		}
		return true
	case plain && key.Code == KeyEnd:
		s.ScrollPageBottom()
		if s.pageSelected() && page.NextOffset != nil && page.Index != nil {
			page.TopPending = false
			current(0, true, page.FollowLatest)
		}
		return true
	case plain && key.IsChar('n') && page.NextOffset != nil:
		current(uint(*page.NextOffset), false, page.FollowLatest)
		return true
	case plain && key.IsChar('p') && page.Offset > 0:
		current(page.Offset-min(page.Offset, pageChunkBytes), false, page.FollowLatest)
		return true
	}
	command, ok := NavigationCommand(key, s)
	if !ok {
		return false
	}
	if read, isRead := command.(protocol.ReadInteractionCommand); isRead {
		a.readPage(read, read.Index == nil && read.Direction == 0)
	} else {
		a.loadPage(command, false, nil)
	}
	return true
}

// prompt sends a main-session prompt, or steers or queues it during a turn.
func (a *app) prompt(text string, attachments []string) bool {
	s := a.state
	if s.Busy {
		if a.queueMode {
			return a.queue(text, attachments)
		}
		return a.steer(strings.TrimSpace(text))
	}
	accepted := a.turnReply(text)
	done := func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		// A refused prompt gets its images back with its text.
		if failure != "" && len(a.attachments) == 0 {
			a.attachments = attachments
		}
		accepted(value, result, failure)
	}
	if !a.request(protocol.PromptCommand{Text: text, Attachments: attachments}, done) {
		return false
	}
	protocol.TraceMark(protocol.TracePromptSent)
	s.Submitted(text, attachments)
	return true
}

func (a *app) queue(text string, attachments []string) bool {
	if len(a.state.Queued) >= queuedLimit {
		a.note("Follow-up queue is full; input was retained.")
		return false
	}
	a.state.Queued = append(a.state.Queued, NewQueuedPrompt(text, attachments))
	a.note("Queued for after the current turn.")
	return true
}

// errRefused means that a notice already told the reason.
var errRefused = errors.New("refused")

var errNotPorted = errors.New("this command is not available in this client yet. Input was retained")

// command runs one slash command. A nil error consumes the draft.
func (a *app) command(text string) error {
	s := a.state
	trimmed := strings.TrimSpace(text)
	words := strings.Fields(trimmed)
	spec := CommandSpecFor(words[0])
	if spec == nil {
		return errNotPorted
	}
	switch spec.Kind {
	case CommandKindBtw, CommandKindRequest, CommandKindExec:
	default:
		if s.Busy && !commandAllowedWhileBusy(spec.Kind) {
			return errors.New("cancel or finish the active turn before using a command")
		}
	}
	usage := errors.New("Usage: " + spec.Usage)
	argument := strings.TrimSpace(strings.TrimPrefix(trimmed, words[0]))
	sent := func(command protocol.Command, handle reply) error {
		if !a.request(command, handle) {
			return errRefused
		}
		return nil
	}
	previous := s.CommandSource
	s.CommandSource = trimmed
	defer func() { s.CommandSource = previous }()
	// A reply shows its note with the command that asked for it.
	report := func(show func(value map[string]jsontext.Value)) reply {
		return a.noteReply(func(value map[string]jsontext.Value) {
			s.CommandSource = trimmed
			defer func() { s.CommandSource = "" }()
			show(value)
		})
	}
	switchSession := func(command protocol.Command, label string) error {
		return sent(command, a.switchReply(trimmed, label))
	}
	mustBeSolo := func() error {
		if len(words) != 1 {
			return usage
		}
		return nil
	}
	// Model and login menus open over the settings window, and Escape
	// returns to it.
	if (spec.Kind == CommandKindModel || spec.Kind == CommandKindLogin) && a.settings == nil {
		a.settings = newSettingsWindow(tabAuth, "")
		a.settings.unloaded = true
	}
	switch spec.Kind {
	case CommandKindNew:
		if err := mustBeSolo(); err != nil {
			return err
		}
		return switchSession(protocol.NewSessionCommand{}, "New session")
	case CommandKindResume:
		switch len(words) {
		case 1:
			return a.openMenu(protocol.ListSessionsCommand{}, func(value map[string]jsontext.Value) (*picker, string) {
				return sessionMenu(value, false)
			})
		case 2:
			return switchSession(protocol.ResumeCommand{Session: words[1]}, "Resumed session")
		}
		return usage
	case CommandKindTree:
		if err := mustBeSolo(); err != nil {
			return err
		}
		return a.tree(false)
	case CommandKindAttach:
		return a.attach(argument)
	case CommandKindClear:
		// The draft that held the command is cleared after it succeeds.
		return mustBeSolo()
	case CommandKindHelp:
		if err := mustBeSolo(); err != nil {
			return err
		}
		a.help = &helpView{}
		return nil
	case CommandKindFs:
		if argument == "" {
			s.CommandNote("Usage: " + spec.Usage)
			return nil
		}
		// The path replaces the draft instead of clearing it.
		a.replacement = quotePath(argument)
		return nil
	case CommandKindHotkeys:
		if err := mustBeSolo(); err != nil {
			return err
		}
		s.CommandNote(HotkeysText())
		return nil
	case CommandKindSendQueue, CommandKindSendSteer:
		if len(words) == 1 {
			return fmt.Errorf("add %s after a message, or use %s always to change the send mode", spec.Name, spec.Name)
		}
		if len(words) != 2 || words[1] != "always" {
			return fmt.Errorf("usage: %s", spec.Usage)
		}
		a.queueMode = spec.Kind == CommandKindSendQueue
		mode := "Send mode: steer (Enter steers the active turn)."
		if a.queueMode {
			mode = "Send mode: queue."
		}
		s.CommandNote(mode)
		return nil
	case CommandKindExec:
		command := argument
		switch {
		case !s.Supports("exec"):
			return errors.New("this server does not support /exec")
		case command == "" || len(command) > execByteLimit || strings.ContainsRune(command, 0):
			return errors.New("enter a command after /exec or ! (at most 16 KiB, without NUL)")
		}
		s.SubmitExec(command)
		return sent(protocol.ExecCommand{Command: command}, report(func(map[string]jsontext.Value) {}))
	case CommandKindBtw:
		if argument == "" {
			return errors.New("enter a message after /btw")
		}
		s.pager().BeginDetached()
		if !a.request(protocol.BtwCommand{Text: argument}, a.turnReply(text)) {
			return errRefused
		}
		// The active turn keeps the live transcript; the side answer has a page.
		if !s.Busy {
			s.Submitted(argument, nil)
			s.MarkDetached()
		}
		return nil
	case CommandKindRequest:
		switch {
		case s.Busy:
			return errors.New("cancel or finish the active turn before using /request")
		case argument == "":
			return errors.New("enter a message after /request")
		}
		return sent(protocol.RequestCommand{Text: argument}, a.turnReply(text))
	case CommandKindThinking:
		effort, err := thinkingEffort(words, s)
		if err != nil {
			return err
		}
		show := report(func(value map[string]jsontext.Value) {
			// A newer request still owns the display.
			if s.effortRequests > 0 {
				return
			}
			s.pendingEffort = nil
			s.setSnapshotField("reasoning_effort", value["reasoning_effort"])
			s.CommandNote(thinkingNote(stringValue(value["reasoning_effort"])))
		})
		if !a.request(protocol.SetThinkingCommand{Effort: effort}, func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
			s.effortRequests--
			if failure != "" {
				s.pendingEffort = nil
			}
			// The notice for this keypress already says when it applies.
			if failure != "" || !boolValue(value["deferred"]) {
				show(value, result, failure)
			}
		}) {
			return errRefused
		}
		// Show the level now; the server applies it later.
		level := ""
		if effort != nil {
			level = *effort
		}
		s.effortRequests++
		s.pendingEffort = &level
		note := thinkingNote(level)
		if s.Busy {
			note += " It applies when the current turn ends."
		}
		s.CommandNote(note)
		return nil
	case CommandKindModel:
		if len(words) != 3 {
			if len(words) == 1 {
				return a.openModels(protocol.ListModelsCommand{}, nil, nil)
			}
			return usage
		}
		return sent(protocol.SelectModelCommand{Provider: words[1], Model: words[2]}, a.modelReply(trimmed))
	case CommandKindGoal:
		return a.goalCommand(trimmed, words, usage)
	case CommandKindAccounts:
		switch {
		case len(words) == 1:
			return a.openSettings(tabAuth, "Providers")
		case len(words) == 2 && protocol.KnownProvider(words[1]):
			return a.openAccounts(words[1])
		}
		return usage
	case CommandKindUsage:
		if err := mustBeSolo(); err != nil {
			return err
		}
		return a.openSettings(tabAuth, "Usage")
	case CommandKindSettings:
		if len(words) != 1 {
			return usage
		}
		return a.openSettings(-1, "")
	case CommandKindApiProxy:
		if len(words) == 2 && words[1] == "configure" {
			return a.openSettings(tabAPIProxy, "")
		}
		action, err := protocol.ParseProxyAction(words[1:])
		if err != nil {
			return err
		}
		return a.proxyCommand(trimmed, action)
	case CommandKindProfiling:
		if err := mustBeSolo(); err != nil {
			return err
		}
		a.picker = a.profileMenu()
		return nil
	case CommandKindStats:
		if err := mustBeSolo(); err != nil {
			return err
		}
		return sent(protocol.StatsCommand{}, report(func(value map[string]jsontext.Value) {
			text := statsReport(value)
			s.LocalBlock("command", text)
			// The transcript can sit on an older page, so the report also
			// opens in a scrollable panel.
			a.help = &helpView{text: text}
			s.Note(statsSummary(value), time.Now())
		}))
	case CommandKindJobs, CommandKindServices, CommandKindAgents:
		if err := mustBeSolo(); err != nil {
			return err
		}
		kinds := map[CommandKind]opsKind{CommandKindJobs: opsJobs, CommandKindServices: opsServices, CommandKindAgents: opsAgents}
		return a.openPanel(kinds[spec.Kind])
	case CommandKindLogin:
		switch {
		case len(words) == 1:
			a.picker = loginMenu(a)
			return nil
		case len(words) == 2 && protocol.KnownProvider(words[1]):
			return a.startLogin(words[1])
		}
		return usage
	case CommandKindMode:
		if len(words) == 1 {
			mode := strings.ToUpper(stringValue(s.Snapshot["mode"]))
			if mode == "" {
				mode = "unknown"
			}
			s.CommandNote("Tool mode: " + mode)
			return nil
		}
		modes := map[string]string{"plan": "plan", "ask": "plan", "exec": "exec", "act": "exec"}
		if len(words) != 2 || modes[words[1]] == "" {
			return usage
		}
		return sent(protocol.SetModeCommand{Mode: modes[words[1]]}, report(func(value map[string]jsontext.Value) {
			mode := stringValue(value["mode"])
			if mode == "" {
				mode = "plan"
			}
			s.setSnapshotField("mode", strings.ToLower(mode))
			s.CommandNote("Tool mode: " + strings.ToUpper(mode) + ".")
		}))
	case CommandKindApprovalPolicy:
		var command protocol.Command
		switch {
		case len(words) == 1 || len(words) == 2 && words[1] == "status":
			command = protocol.SetApprovalPolicyCommand{}
		case len(words) == 2 && words[1] == "profile":
			command = protocol.ApprovalProfileCommand{}
		case len(words) == 2 && slices.Contains([]string{"off", "lax", "strict"}, words[1]):
			command = protocol.SetApprovalPolicyCommand{Mode: &words[1]}
		default:
			return usage
		}
		return sent(command, report(func(value map[string]jsontext.Value) {
			if entries, ok := snapshotArray(value["entries"]); ok {
				s.CommandNote(profileNote(entries, stringValue(value["path"])))
				return
			}
			policy := stringValue(value["approval_policy"])
			if policy == "" {
				policy = "lax"
			}
			s.setSnapshotField("approval_policy", policy)
			s.CommandNote("Approval policy: " + policy + ".")
		}))
	case CommandKindSandbox:
		command := protocol.SetSandboxCommand{}
		switch {
		case len(words) == 1 || len(words) == 2 && words[1] == "status":
		case len(words) == 2 && s.Busy:
			return errors.New("cancel or finish the active turn before changing the sandbox backend")
		case len(words) == 2 && words[1] == "default":
			command.Reset = true
		case len(words) == 2 && slices.Contains([]string{"none", "bubblewrap", "docker", "podman"}, words[1]):
			command.Backend = &words[1]
		default:
			return usage
		}
		return sent(command, report(func(value map[string]jsontext.Value) {
			text, applied := sandboxNote(value)
			// The server rebuilt the environment, so read the history again.
			a.historyRead = a.historyRead && !applied
			s.CommandNote(text)
		}))
	case CommandKindDelegate:
		var enabled *bool
		switch {
		case len(words) == 1:
		case len(words) == 2 && (words[1] == "on" || words[1] == "off"):
			on := words[1] == "on"
			enabled = &on
		case len(words) == 2 && words[1] == "status":
			object, _ := snapshotObject(s.Snapshot["delegation"])
			s.CommandNote(delegationNote(boolValue(object["enabled"])))
			return nil
		default:
			return usage
		}
		return sent(protocol.SetDelegationCommand{Enabled: enabled}, report(func(value map[string]jsontext.Value) {
			on := boolValue(value["enabled"])
			object, ok := snapshotObject(s.Snapshot["delegation"])
			if !ok {
				object = map[string]jsontext.Value{}
			}
			object["enabled"] = value["enabled"]
			s.setSnapshotField("delegation", object)
			s.CommandNote(delegationNote(on))
		}))
	case CommandKindAdhd:
		current := boolValue(s.Snapshot["adhd"])
		enabled := !current
		switch {
		case len(words) == 1:
		case len(words) == 2 && (words[1] == "on" || words[1] == "off"):
			enabled = words[1] == "on"
		case len(words) == 2 && words[1] == "status":
			state := "ADHD OFF"
			if current {
				state = "ADHD ON"
			}
			s.CommandNote(state)
			return nil
		default:
			return usage
		}
		return sent(protocol.SetAdhdCommand{Enabled: enabled}, report(func(map[string]jsontext.Value) {}))
	case CommandKindCompact:
		if err := mustBeSolo(); err != nil {
			return err
		}
		if s.ManualCompaction {
			return errors.New("compaction is in progress")
		}
		now := time.Now()
		s.ManualCompaction = true
		s.ManualPhase = compactionPhase{Started: &now}
		handle := report(func(value map[string]jsontext.Value) { s.CommandNote(compactNote(value)) })
		return sent(protocol.CompactCommand{}, func(value map[string]jsontext.Value, raw jsontext.Value, failure string) {
			s.CompactionAnswered()
			handle(value, raw, failure)
		})
	case CommandKindStorage:
		if len(words) == 1 {
			return a.openSettings(storageTab(), storageSection)
		}
		if len(words) != 2 || words[1] != "clean" {
			return usage
		}
		return sent(protocol.CleanStorageCommand{}, report(func(value map[string]jsontext.Value) {
			s.CommandNote(storageNote(value))
		}))
	case CommandKindSession:
		session := s.Session()
		switch {
		case len(words) == 1:
			s.CommandNote(sessionSummary(s))
			return nil
		case len(words) == 2 && words[1] == "delete":
			if session == "" {
				return errors.New("session is not ready")
			}
			return switchSession(protocol.DeleteSessionCommand{Session: session}, "Session moved to trash for 7 days. New session")
		case len(words) == 2 && words[1] == "trash":
			return a.openMenu(protocol.ListSessionTrashCommand{}, func(value map[string]jsontext.Value) (*picker, string) {
				return sessionMenu(value, true)
			})
		}
		return usage
	case CommandKindBranch, CommandKindRewind:
		return a.fork(spec, argument, usage, switchSession)
	}
	return errNotPorted
}

// fork branches at the current page, or rewinds to a page number. It asks first
// when the change moves queued work.
func (a *app) fork(spec *CommandSpec, argument string, usage error, switchSession func(protocol.Command, string) error) error {
	s := a.state
	session := s.Session()
	if session == "" {
		return errors.New("session is not ready; no branch was created")
	}
	confirmed := func(send func() error) error {
		prompt := ""
		if s.Busy {
			prompt = "A turn is active. The server will refuse to branch until it finishes. "
		}
		if count := len(s.Queued); count > 0 {
			prompt += fmt.Sprintf("%d queued follow-up(s) will move to the new branch. ", count)
		}
		if count := len(a.attachments); count > 0 {
			prompt += fmt.Sprintf("%d pending attachment(s) will be kept. ", count)
		}
		if prompt == "" {
			return send()
		}
		a.confirm = &confirmation{prompt: prompt + "Continue?", accept: func() {
			if err := send(); err != nil && !errors.Is(err, errRefused) {
				a.noteError(err)
			}
		}}
		return nil
	}
	start := func(command protocol.Command, label string) error {
		return confirmed(func() error { return switchSession(command, label) })
	}
	if spec.Kind == CommandKindRewind {
		page, err := strconv.ParseUint(argument, 10, 64)
		if argument == "" {
			return confirmed(func() error { return a.tree(true) })
		}
		if err != nil || page == 0 {
			return usage
		}
		return start(protocol.RewindSessionCommand{Session: session, Page: page}, "Rewound")
	}
	pager := s.pager()
	if pager.Detached {
		return errors.New("detached pages cannot be branched; open a prompt page first")
	}
	page := uint64(0)
	if pager.Index != nil {
		page = uint64(*pager.Index) + 1
	} else if object, ok := snapshotObject(s.Snapshot["page"]); ok && object["index"] != nil {
		page = snapshotUint(object["index"]) + 1
	}
	if page == 0 {
		return errors.New("no confirmed page is selected; no branch was created")
	}
	command := protocol.BranchSessionCommand{Session: session, Page: page}
	if argument != "" {
		if utf8.RuneCountInString(argument) > branchNameLimit ||
			strings.ContainsFunc(argument, func(c rune) bool { return unicode.IsControl(c) || c == '/' || c == '\\' }) {
			return errors.New("branch name must be 1-80 printable characters without / or \\")
		}
		command.Name = &argument
	}
	return start(command, "Branched")
}

func (a *app) tree(rewind bool) error {
	session := a.state.Session()
	if session == "" {
		return errors.New("session is not ready")
	}
	return a.openMenu(protocol.SessionTreeCommand{Session: session}, func(value map[string]jsontext.Value) (*picker, string) {
		return treeMenu(value, rewind)
	})
}

// modelReply reports the route and then applies the reply as a snapshot.
func (a *app) modelReply(source string) reply {
	return func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		if failure != "" {
			a.note(failure)
			return
		}
		s := a.state
		s.CommandSource = source
		defer func() { s.CommandSource = "" }()
		route := routeLabel(stringValue(value["provider"]), stringValue(value["model"]))
		if value["deferred"] != nil {
			s.CommandNote("Model selection queued: " + route)
			return
		}
		s.CommandNote("Primary model: " + route)
		a.showInSettings()
		if err := s.AcceptResult(result, time.Now()); err != nil {
			a.noteError(err)
		}
	}
}

func thinkingNote(level string) string {
	if level == "" {
		level = "default"
	}
	return "Thinking level: " + level + "."
}

func thinkingEffort(words []string, s *ClientState) (*string, error) {
	switch {
	case len(words) == 1:
		levels, ok := snapshotArray(s.Snapshot["reasoning_efforts"])
		if !ok || len(levels) == 0 {
			return nil, errors.New("this model has no selectable thinking levels")
		}
		current, _ := s.thinkingLevel()
		next := 0
		for index, level := range levels {
			if stringValue(level) == current {
				next = (index + 1) % len(levels)
				break
			}
		}
		if levels[next].Kind() != '"' {
			return nil, errors.New("invalid thinking levels")
		}
		value := stringValue(levels[next])
		return &value, nil
	case len(words) == 2 && words[1] == "default":
		return nil, nil
	case len(words) == 2:
		level := words[1]
		if level == "off" {
			level = "none"
		}
		return &level, nil
	}
	return nil, errors.New("usage: /thinking [level|default]")
}

func routeLabel(provider, model string) string {
	switch {
	case provider != "" && model != "":
		return provider + "/" + model
	case provider != "":
		return provider + "/no model"
	case model != "":
		return "no provider/" + model
	}
	return "no model selected"
}

func delegationNote(enabled bool) string {
	if enabled {
		return "Sub-agents: ON"
	}
	return "Sub-agents: OFF"
}

func compactNote(value map[string]jsontext.Value) string {
	switch {
	case boolValue(value["accepted"]):
		return "Compaction started."
	case boolValue(value["compacted"]) && boolValue(value["projected"]):
		return "Context compacted."
	case boolValue(value["compacted"]):
		return fmt.Sprintf("Context compacted through page %d.", snapshotUint(value["through"]))
	}
	return "Nothing to compact: no older interaction."
}

// sandboxNote reports the running backend, the stored choice, and the default.
func sandboxNote(value map[string]jsontext.Value) (string, bool) {
	text := func(key, fallback string) string {
		if found := stringValue(value[key]); found != "" {
			return found
		}
		return fallback
	}
	running := text("backend", "unknown")
	next, configured := text("next", running), text("configured", "unknown")
	applied := boolValue(value["applied"])
	if applied || running == next {
		return fmt.Sprintf("Sandbox backend: %s. Configured default: %s.", running, configured), applied
	}
	return fmt.Sprintf("Sandbox backend: %s. Stored choice: %s. Configured default: %s. The running backend could not be replaced; retry with /sandbox %s.", running, next, configured, next), false
}

func storageNote(value map[string]jsontext.Value) string {
	count := func(key string) uint64 { return snapshotUint(value[key]) }
	sessions, scratch, tools := count("sessions_deleted"), count("shell_entries_deleted"), count("tools_pruned")
	if sessions == 0 && scratch == 0 && tools == 0 {
		return "Storage clean: nothing to remove."
	}
	line := fmt.Sprintf("Storage clean: %s freed · %d session(s) · %d scratch dir(s) · %d archived output(s)",
		humanBytes(count("bytes_freed")), sessions, scratch, tools)
	if live := count("live_skipped"); live > 0 {
		line += fmt.Sprintf(" · kept %d live", live)
	}
	if failed := count("errors"); failed > 0 {
		line += fmt.Sprintf(" · %d failed", failed)
	}
	return line
}

func profileNote(entries []jsontext.Value, path string) string {
	type entry struct {
		Lax     string `json:"lax"`
		Mode    string `json:"mode"`
		Command string `json:"command"`
	}
	rows := make([]entry, len(entries))
	counts := map[string]int{}
	for index, raw := range entries {
		_ = json.Unmarshal(raw, &rows[index])
		counts[rows[index].Lax]++
	}
	var note strings.Builder
	fmt.Fprintf(&note, "approval profile: %d commands · lax pass/ask/block %d/%d/%d · file %s", len(rows), counts["pass"], counts["ask"], counts["block"], path)
	for index := len(rows) - 1; index >= max(0, len(rows)-profileNoteRows); index-- {
		row := rows[index]
		command := []rune(strings.Join(strings.Fields(row.Command), " "))
		if len(command) > profileRowChars {
			command = append(command[:profileRowChars-1], '…')
		}
		mode, verdict := row.Mode, row.Lax
		if mode == "" {
			mode = "?"
		}
		if verdict == "" {
			verdict = "?"
		}
		fmt.Fprintf(&note, " · [%s %s] %s", mode, verdict, string(command))
	}
	return note.String()
}

func sessionSummary(s *ClientState) string {
	text := func(key, fallback string) string {
		if found := stringValue(s.Snapshot[key]); found != "" {
			return found
		}
		return fallback
	}
	number := func(key, fallback string) string {
		if s.Snapshot[key].Kind() != '0' {
			return fallback
		}
		return strconv.FormatUint(snapshotUint(s.Snapshot[key]), 10)
	}
	mode := strings.ToUpper(text("mode", ""))
	if mode == "" {
		mode = "unknown"
	}
	return fmt.Sprintf("Session: %s\nWorkspace: %s\n%s · %s · pages %s · history %s\nTokens: in %d · out %d · history bytes %s · context limit %s",
		text("session", "not available"), text("workspace", "not available"), mode,
		routeLabel(text("provider", ""), text("model", "")),
		number("page_count", strconv.FormatUint(uint64(s.pager().Total), 10)), number("history_entries", "unknown"),
		s.InputTokens, s.OutputTokens, number("raw_history_bytes", "unknown"), number("context_limit", "unknown"))
}

// steerReply tells what the server did with a steering message.
func (a *app) steerReply(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
	switch {
	case failure != "":
		a.note(failure)
	case boolValue(value["applied"]):
		a.state.CommandNote("Steering applied.")
	case boolValue(value["queued"]):
		a.state.CommandNote("Steering queued for the current turn.")
	default:
		a.state.CommandNote("Steering request accepted.")
	}
}
