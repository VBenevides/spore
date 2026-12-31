package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// ClientState combines protocol, live display and session-scoped metadata.
// Command panels and reader-local shell events are separate consumers;
// ApplyEvent explicitly reports events that still require those consumers.
// No method grants authority, reads credentials or invokes a local tool.
type ClientState struct {
	ClientProtocol
	View               TranscriptView
	Busy               bool
	ActiveTurn         *string
	SideTurn           *string
	DetachedTurn       *string
	Pages              *Pager
	Blocks             Blocks
	Execs              []ExecBlock
	PendingExecOrigins []pendingExecOrigin
	CommandOutput      []SavedCommandBlock
	CommandSource      string
	transcriptWindow   int
	// transcriptStart is the first live entry of the last frame.
	transcriptStart                     int
	sectionHashes                       sectionHashCache
	CancelPrompt, CancellationRequested bool
	Activity                            Activity
	Status                              string
	ManualCompaction                    bool
	ManualPhase, TurnPhase              compactionPhase
	Submissions                         uint64
	Notes                               []string
	NoticeDeadline                      time.Time
	CommandNoteText                     *string
	// pendingEffort is the newest requested thinking level; "" is the default.
	pendingEffort                                                               *string
	effortRequests                                                              int
	Approval                                                                    *protocol.ApprovalRequest
	ApprovalCursor                                                              int
	ApprovalArea                                                                *Rect
	Question                                                                    *QuestionForm
	QuestionArea                                                                *Rect
	Tasks                                                                       *protocol.TaskBoard
	ShowTasks                                                                   bool
	TaskScroll                                                                  uint16
	Goal                                                                        jsontext.Value
	GoalTemplates                                                               []jsontext.Value
	GoalResumePage                                                              bool
	Accounts                                                                    []protocol.AccountSummary
	LinkHits                                                                    []LinkHit
	Skills                                                                      []SkillSpec
	Agents                                                                      []AgentRow
	ShowAgents                                                                  bool
	AgentScroll                                                                 uint16
	RunningJobs, RunningServices                                                int
	InputTokens, OutputTokens, CacheReadTokens, CacheWriteTokens, ContextTokens uint64
	InteractionOutputStart, InteractionContextStart                             uint64
	CacheRoute                                                                  string
	CacheBase                                                                   [3]uint64
	CacheReset                                                                  bool
	Preferences                                                                 Preferences
	Quota                                                                       *ActiveQuota
	UsageAccounts                                                               []protocol.UsageAccount
	footerGit                                                                   *Latest[string, gitSnapshot]
	autoResumeNotice, readOnlyNotice                                            string
	autoResumeNoticed, readOnlyNoticed                                          bool
	Selection                                                                   *ScreenSelection
	TranscriptSelection                                                         *TranscriptSelection
	TranscriptCaret                                                             *TranscriptPoint
	TranscriptFocused                                                           bool
	TranscriptScroll                                                            uint16
	TranscriptMaxScroll                                                         uint16
	PageMaxScroll                                                               uint16
	TranscriptAnchor                                                            *uint16
	TranscriptArea                                                              *Rect
	TranscriptViewRows                                                          int
	TranscriptNative                                                            bool
	// NativeImages are the placements of the last frame.
	NativeImages []NativeImage
	// Images draws attachment thumbnails.
	Images                      *imageStore
	TranscriptNativeAttachments bool
	TranscriptAlternate         bool
	ScrollHint                  *Rect
	ComposerArea                *Rect
	ComposerGutter              int
	ComposerScroll              int
	ComposerManualScroll        *int
	ComposerMaxScroll           int
	HelpScroll                  *uint16
	OverlayText                 *string
	HelpSearch                  *string
	HelpMatch                   *string
	HelpMatchRow                *int
	HelpMaxScroll               uint16
	ProxyStatus                 jsontext.Value
	ProxyScroll                 uint16
	ProxyPolling                bool
	Queued                      []QueuedPrompt
}
type TurnOutcome struct {
	Turn, Text, Status string
	Primary            bool
}
type AppliedEvent struct {
	Accepted, Handled bool
	Terminal          *TurnOutcome
}

const NoticeTTL = 10 * time.Second

func (s *ClientState) Note(text string, now time.Time) {
	s.CommandNoteText = nil
	s.Notes = append(s.Notes, Sanitize(text))
	if len(s.Notes) > 20 {
		s.Notes = s.Notes[len(s.Notes)-20:]
	}
	s.NoticeDeadline = now.Add(10 * time.Second)
}
func (s *ClientState) ExpireNotices(now time.Time) bool {
	if s.NoticeDeadline.IsZero() || now.Before(s.NoticeDeadline) {
		return false
	}
	s.Notes = nil
	s.NoticeDeadline = time.Time{}
	return true
}

// thinkingLevel is the level that the next cycle starts from. A request that
// the server has not applied yet wins over the snapshot.
func (s *ClientState) thinkingLevel() (string, bool) {
	if s.pendingEffort != nil && (s.effortRequests > 0 || s.Busy) {
		return *s.pendingEffort, true
	}
	return snapshotString(s.Snapshot["reasoning_effort"])
}

func (s *ClientState) Submitted(text string, images []string) {
	s.AdvanceLiveCommands()
	// A level that waited for an earlier turn is in the snapshot by now.
	if s.effortRequests == 0 {
		s.pendingEffort = nil
	}
	s.Busy = true
	// A newer prompt replaces a goal turn that had not started yet.
	s.GoalResumePage = false
	s.Submissions = saturatingAdd(s.Submissions, 1)
	s.CancelPrompt = false
	s.CancellationRequested = false
	s.CommandNoteText = nil
	s.clearSelection()
	s.ActiveTurn = nil
	s.Activity = Activity{}
	s.InteractionOutputStart = s.OutputTokens
	s.InteractionContextStart = s.ContextTokens
	s.View.Submitted(text, images)
	s.sectionHashes.trim(0)
	s.submittedPage()
	s.Blocks.ClearFocus()
	s.Status = "Waiting for model"
}
func saturatingAdd(a, b uint64) uint64 {
	if b > math.MaxUint64-a {
		return math.MaxUint64
	}
	return a + b
}
func snapshotUint(raw jsontext.Value) uint64 {
	var n uint64
	if raw.Kind() == '0' {
		_ = json.Unmarshal(raw, &n)
	}
	return n
}
func (s *ClientState) Session() string { return stringValue(s.Snapshot["session"]) }
func (s *ClientState) setSnapshotField(key string, value any) {
	if s.Snapshot == nil {
		s.Snapshot = map[string]jsontext.Value{}
	}
	raw, e := json.Marshal(value)
	if e == nil {
		s.Snapshot[key] = raw
	}
}
func (s *ClientState) reconcileSnapshot(previous map[string]jsontext.Value, now time.Time) {
	session := s.Session()
	changed := string(previous["session"]) != string(s.Snapshot["session"])
	if string(s.Snapshot["auto_resumed"]) == "true" && string(previous["auto_resumed"]) != "true" && (!s.autoResumeNoticed || s.autoResumeNotice != session) {
		s.autoResumeNotice = session
		s.autoResumeNoticed = true
		s.Note("Session auto resumed; use /new to start fresh.", now)
	}
	if string(s.Snapshot["read_only_host"]) == "true" && (!s.readOnlyNoticed || s.readOnlyNotice != session) {
		s.readOnlyNotice = session
		s.readOnlyNoticed = true
		reason := strings.Join(strings.Fields(Sanitize(stringValue(s.Snapshot["read_only_reason"]))), " ")
		if reason == "" {
			reason = "read-only mode is enforced"
		}
		s.Note("Read-only host inspection: "+reason+". Backend none; inspect/read only; EXEC, edits, shell, jobs, and delegation are unavailable.", now)
	}
	if changed {
		s.CancelPrompt = false
		s.CancellationRequested = false
		s.ContextTokens = 0
		s.InteractionContextStart = 0
		s.CacheRoute = ""
		s.CacheBase = [3]uint64{}
		s.CacheReset = false
		s.Approval = nil
		s.View.tools = nil
		s.Question = nil
		s.Tasks = nil
		s.SideTurn = nil
		s.ManualCompaction = false
		s.ManualPhase = compactionPhase{}
		s.TurnPhase = compactionPhase{}
		s.RunningJobs = 0
		s.RunningServices = 0
		s.Activity = Activity{}
		s.DetachedTurn = nil
		s.ShowTasks = false
		s.TaskScroll = 0
		s.ProxyStatus = nil
		s.ProxyScroll = 0
		s.GoalResumePage = false
		if !s.Busy {
			s.Status = "Ready"
		}
		s.Pages = NewPager()
		s.sectionHashes.trim(0)
		s.loadDetachedPages()
		s.LoadCommandOutput()
	}
	usage := jsonObject(s.Snapshot["usage"])
	s.InputTokens = snapshotUint(usage["input_tokens"])
	s.OutputTokens = snapshotUint(usage["output_tokens"])
	s.CacheReadTokens = snapshotUint(usage["cache_read_tokens"])
	s.CacheWriteTokens = snapshotUint(usage["cache_write_tokens"])
	s.ContextTokens = snapshotUint(s.Snapshot["context_used"])
	s.Agents = parseAgents(s.Snapshot)
	s.Skills = ParseSkills(s.Snapshot)
	if len(s.Agents) == 0 {
		s.ShowAgents = false
	}
	if !s.Busy && (len(s.View.Entries) == 0 || changed) {
		raw, _ := json.Marshal(s.Snapshot)
		s.View = TranscriptView{Entries: SnapshotEntries(raw)}
	}
	s.snapshotPages()
	s.SelectQuota()
	if active := optionalPageBool(s.Snapshot["compacting"]); active != nil && (*active || s.IsCompacting()) {
		s.contextCompaction("", *active, nil, now)
	}
	s.trackCacheRoute()
}
func (s *ClientState) trackCacheRoute() {
	route := stringValue(s.Snapshot["provider"]) + "/" + stringValue(s.Snapshot["model"])
	if s.CacheRoute == route {
		return
	}
	if s.CacheRoute != "" {
		s.CacheBase = [3]uint64{s.CacheReadTokens, s.CacheWriteTokens, s.InputTokens}
		s.CacheReset = true
	}
	s.CacheRoute = route
}
func (s *ClientState) AcceptResult(raw jsontext.Value, now time.Time) error {
	previous := s.Snapshot
	result := jsonObject(raw)
	if e := s.ClientProtocol.AcceptResult(raw); e != nil {
		return e
	}
	if result["state"] != nil || result["session"] != nil && result["accepted"] == nil {
		s.reconcileSnapshot(previous, now)
		if result["state"] != nil {
			s.Status = "Ready"
		}
	}
	return nil
}
func (s *ClientState) BeginSideTurn(session, turn string) error {
	if s.SideTurn != nil {
		return errors.New("a side answer is already active")
	}
	if !protocol.ValidDisplaySession(session) || turn == "" {
		return errors.New("invalid side session or turn identity")
	}
	s.SideTurn = &turn
	p := s.pager()
	p.Detach(session)
	p.BeginStream(session, turn)
	return nil
}
func sameTurn(id *string, turn string) bool { return id != nil && *id == turn }
func elapsedDuration(milliseconds uint64) time.Duration {
	if milliseconds > uint64(math.MaxInt64/int64(time.Millisecond)) {
		return time.Duration(math.MaxInt64)
	}
	return time.Duration(milliseconds) * time.Millisecond
}
func (s *ClientState) recoverActivity(turn string, kind protocol.EventKind, now time.Time) {
	executing := false
	switch k := kind.(type) {
	case protocol.ToolStartedEvent, protocol.TextDeltaEvent, protocol.ReasoningDeltaEvent, protocol.TurnElapsedEvent:
		executing = true
	case protocol.RequestStartedEvent:
		executing = k.Purpose == "main" || k.Purpose == "continuation"
	}
	if executing && turn != "" && !s.View.Transcript.Finished(turn) && (s.ActiveTurn == nil || sameTurn(s.ActiveTurn, turn)) {
		s.Busy = true
		if s.ActiveTurn == nil {
			s.Status = "Waiting for model"
		}
		if s.ActiveTurn == nil || !s.Activity.Started() {
			s.Activity.Start(now)
		}
		s.ActiveTurn = &turn
	}
}
func (s *ClientState) ApplyEvent(event protocol.Event, now time.Time) (AppliedEvent, error) {
	previous := s.Snapshot
	accepted, e := s.AcceptEvent(event)
	if e != nil || !accepted {
		return AppliedEvent{}, e
	}
	result := AppliedEvent{Accepted: true, Handled: true}
	turn := ""
	if event.TurnID != nil {
		turn = *event.TurnID
	}
	if sameTurn(s.SideTurn, turn) || s.Pages != nil && s.Pages.Live != nil && s.Pages.Live.Turn == turn {
		result.Handled, result.Terminal = s.sideEvent(turn, event.Kind, now)
		return result, nil
	}
	s.recoverActivity(turn, event.Kind, now)
	switch event.Kind.(type) {
	case protocol.TurnStartedEvent, protocol.TurnFinishedEvent, protocol.ToolFinishedEvent, protocol.ExecFinishedEvent:
		s.ExpireFooterGit(gitChangesTTL)
	}
	switch kind := event.Kind.(type) {
	case protocol.StateEvent:
		s.reconcileSnapshot(previous, now)
	case protocol.PageStateEvent:
		s.pageState(kind.Page, kind.Total, now)
	case protocol.TurnStartedEvent:
		primary := s.ActiveTurn == nil
		if primary && s.GoalResumePage {
			s.GoalResumePage = false
			s.Submitted("Continue your goal", nil)
		} else if primary && s.automaticGoalTurn() {
			if s.ScrolledBack() > 0 {
				if s.pageSelected() {
					s.pager().FollowLatest = false
				}
			} else {
				s.Submitted("Continue your goal", nil)
			}
		}
		s.Busy = true
		if primary {
			s.CancelPrompt = false
			s.ActiveTurn = &turn
			s.Activity.Start(now)
			s.Status = "Model running"
		}
		s.View.Apply(turn, kind)
	case protocol.TurnFinishedEvent:
		if sameTurn(s.DetachedTurn, turn) {
			s.DetachedTurn = nil
		}
		primary := s.ActiveTurn == nil || sameTurn(s.ActiveTurn, turn)
		text := kind.Text
		if kind.Status == "failed" && strings.TrimSpace(text) == "" {
			text = "Interaction failed without a diagnostic from the server."
		}
		result.Terminal = &TurnOutcome{turn, text, kind.Status, primary}
		if !primary {
			s.View.Transcript.Finish(turn, text)
			return result, nil
		}
		wasFinished := s.View.Transcript.Finished(turn)
		s.View.Finish(turn, text, kind.Status)
		s.TurnPhase = compactionPhase{}
		if p := s.pager(); p.FollowLatest {
			p.Text = nil
			p.Sections = nil
		}
		s.Approval = nil
		s.Busy = false
		s.CancelPrompt = false
		s.CancellationRequested = false
		s.ActiveTurn = nil
		s.Activity.Finish(now)
		s.Status = kind.Status
		if s.IsCompacting() {
			s.Status = "Compacting context"
		}
		// The terminal event belongs to this live turn even if the page
		// snapshot is absent, stale, or points at a page being read.
		if kind.ElapsedMS != nil && !wasFinished {
			s.pushTimer(*kind.ElapsedMS)
		}
	case protocol.PromptWithdrawnEvent:
		s.View.Apply(turn, kind)
		s.Busy = false
		s.ActiveTurn = nil
		s.CancelPrompt = false
		s.CancellationRequested = false
		s.Status = "Cancelled"
		if s.pager().FollowLatest {
			p := s.pager()
			p.PromptID = nil
			p.Index = nil
			p.Text = nil
			p.Sections = nil
		}
	case protocol.TextDeltaEvent:
		s.Status = "Receiving model output"
		s.View.Apply(turn, kind)
	case protocol.ResponseDiscardedEvent:
		s.pager().DiscardStream(turn, kind.TextBytes, kind.ReasoningBytes)
		s.View.Apply(turn, kind)
	case protocol.ExecStartedEvent:
		s.StartExec(kind.ID, kind.Command)
	case protocol.ExecFinishedEvent:
		s.FinishExec(kind.ID, kind.Output, kind.IsError)
	case protocol.ReasoningDeltaEvent:
		s.Status = "Thinking"
		s.View.Apply(turn, kind)
	case protocol.ToolStartedEvent:
		s.Status = "Running " + kind.Name
		s.View.Apply(turn, kind)
	case protocol.ToolFinishedEvent:
		s.Status = "Tool completed"
		if kind.IsError {
			s.Status = "Tool failed"
		}
		s.View.Apply(turn, kind)
	case protocol.RequestStartedEvent:
		if s.Busy && sameTurn(s.ActiveTurn, turn) {
			s.Status = "Waiting for model"
			if kind.Purpose == "context_retry" {
				s.Status = "Retrying"
			}
		}
	case protocol.TurnElapsedEvent:
		if s.Busy {
			s.Activity.Sample(elapsedDuration(kind.ElapsedMS), now)
		}
	case protocol.UsageEvent:
		s.InputTokens = saturatingAdd(s.InputTokens, kind.InputTokens)
		s.OutputTokens = saturatingAdd(s.OutputTokens, kind.OutputTokens)
		s.CacheReadTokens = saturatingAdd(s.CacheReadTokens, kind.CacheReadTokens)
		s.CacheWriteTokens = saturatingAdd(s.CacheWriteTokens, kind.CacheWriteTokens)
		if prompt := saturatingAdd(saturatingAdd(kind.InputTokens, kind.CacheReadTokens), kind.CacheWriteTokens); prompt > 0 {
			s.ContextTokens = prompt
			s.setSnapshotField("context_estimated", false)
		}
	case protocol.ContextSizeEvent:
		if turn == "" || sameTurn(s.ActiveTurn, turn) {
			s.ContextTokens = kind.Tokens
			s.setSnapshotField("context_used", kind.Tokens)
			s.setSnapshotField("context_estimated", kind.Estimated)
		}
	case protocol.TasksStateEvent:
		if e := kind.Board.Validate(); e != nil {
			return result, e
		}
		if kind.Board.SessionID == s.Session() && (s.Tasks == nil || s.Tasks.Revision <= kind.Board.Revision) {
			s.Tasks = &kind.Board
		}
	case protocol.QuestionStateEvent:
		if kind.SessionID != s.Session() {
			break
		}
		if kind.Question != nil {
			if kind.Question.SessionID != kind.SessionID {
				return result, errors.New("question session identity mismatch")
			}
			form, e := NewQuestionForm(*kind.Question)
			if e != nil {
				return result, e
			}
			s.Question = form
		} else {
			s.Question = nil
		}
	case protocol.ToolApprovalRequestedEvent:
		if kind.Request.Session != s.Session() {
			break
		}
		s.Approval = &kind.Request
		s.ApprovalCursor = 0
		name := []rune(kind.Request.Name)
		if len(name) > 64 {
			name = name[:64]
		}
		display := Sanitize(string(name))
		if display == "" {
			display = "unknown"
		}
		risk := ""
		if kind.Request.Risk != nil {
			switch *kind.Request.Risk {
			case "low", "medium", "high":
				risk = " (risk: " + *kind.Request.Risk + ")"
			}
		}
		s.Note("Tool approval pending"+risk+". Review "+display+" arguments in the approval dialog. Argument values are omitted from notices. Up and Down move the highlight, Enter answers the highlighted choice: Allow once, Allow and remember, or Deny. Ctrl+Y allows this call once. Ctrl+A or Ctrl+Shift+Y always allows this exact command or path. Ctrl+N, Ctrl+C, or Escape denies. The prompt waits until you answer or cancel.", now)
	case protocol.ApprovalEvent:
		s.Note(fmt.Sprintf("Approval %s for %s is not granted automatically.", kind.ApprovalID, kind.Tool), now)
	case protocol.AccountsStateEvent:
		s.Accounts = kind.Accounts
	case protocol.JobsStateEvent:
		if kind.SessionID != s.Session() {
			break
		}
		s.RunningJobs = 0
		s.RunningServices = 0
		for _, job := range kind.Jobs {
			if job.Kind == protocol.KindJob && (job.Status == protocol.JobRunning || job.Status == protocol.JobStalled) {
				s.RunningJobs++
			}
			if job.Kind == protocol.KindService && job.Status == protocol.JobRunning {
				s.RunningServices++
			}
		}
	case protocol.JobStorageErrorEvent:
		if kind.SessionID == s.Session() {
			s.Note("Job storage error: "+kind.Message, now)
		}
	case protocol.NoticeEvent:
		s.Note(kind.Message, now)
	case protocol.RestartingEvent:
		s.Status = "Restarting to apply settings"
		text := "Restarting the server to apply saved settings"
		if len(kind.Keys) > 0 {
			text = "Restarting the server to apply " + strings.Join(kind.Keys, ", ")
		}
		s.Note(text, now)
	case protocol.RestartedEvent:
	case protocol.ToolTimingEvent, protocol.VerificationEvidenceEvent, protocol.RequestCompositionEvent, protocol.RequestSentEvent, protocol.RequestHeadersEvent, protocol.RequestFirstResponseEvent, protocol.RequestFinishedEvent:
	default:
		result.Handled = s.auxiliaryEvent(turn, event.Kind, now) || s.View.Apply(turn, event.Kind)
	}
	return result, nil
}
