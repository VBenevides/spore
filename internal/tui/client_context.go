package tui

import (
	"fmt"
	"math"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

type compactionPhase struct {
	Started *time.Time
	Stage   *string
}

func (s *ClientState) IsCompacting() bool {
	return s.ManualPhase.Started != nil || s.TurnPhase.Started != nil
}
func (s *ClientState) CompactionStage() *string {
	if s.ManualPhase.Started != nil {
		return s.ManualPhase.Stage
	}
	return s.TurnPhase.Stage
}
func (s *ClientState) CanCancel() bool { return s.Busy || s.IsCompacting() }
func (s *ClientState) ComposerEscape(guard *CancelGuard, nowMS uint64) bool {
	if !s.CanCancel() {
		s.CancelPrompt = false
		guard.Reset()
		return false
	}
	cancel := guard.Press(nowMS, s.ActiveTurn)
	s.CancelPrompt = !cancel
	return cancel
}
func (s *ClientState) RequestCancellation() {
	s.CancellationRequested = true
	s.CancelPrompt = false
	s.Status = "Cancellation requested"
}
func (s *ClientState) Disconnected(now time.Time) {
	s.ManualPhase = compactionPhase{}
	s.TurnPhase = compactionPhase{}
	s.ManualCompaction = false
	s.Activity.Finish(now)
	s.Busy = false
	s.CancelPrompt = false
	s.CancellationRequested = false
	s.Status = "Disconnected"
	s.Question = nil
	s.Approval = nil
	s.View.tools = nil
}
func (s *ClientState) CompactionAnswered() {
	s.ManualCompaction = false
	s.ManualPhase = compactionPhase{}
	if !s.Busy {
		s.CancellationRequested = false
		s.CancelPrompt = false
		s.Status = "Ready"
		if s.IsCompacting() {
			s.Status = "Compacting context"
		}
	}
}
func (s *ClientState) contextCompaction(turn string, active bool, stage *string, now time.Time) {
	if turn != "" && !sameTurn(s.ActiveTurn, turn) {
		return
	}
	phase := &s.ManualPhase
	if turn != "" {
		phase = &s.TurnPhase
	}
	if active {
		if phase.Started == nil {
			started := now
			phase.Started = &started
		}
		if stage != nil {
			phase.Stage = copyStringPointer(stage)
		}
	} else {
		*phase = compactionPhase{}
	}
	s.Status = "Ready"
	if s.IsCompacting() {
		s.Status = "Compacting context"
	} else if s.Busy {
		s.Status = "Waiting for model"
	}
}
func (s *ClientState) compactionReport(turn string, k protocol.CompactionReportEvent, now time.Time) {
	if turn != "" && !sameTurn(s.ActiveTurn, turn) {
		return
	}
	if k.Discarded {
		s.Note("Discarded a stale prepared context summary.", now)
		return
	}
	if k.Reused {
		s.Note("Applied a prepared context summary.", now)
		return
	}
	cache := ""
	if k.CacheReadTokens > 0 {
		cache = fmt.Sprintf(" · cache read %d", k.CacheReadTokens)
	}
	fallback := ""
	if k.Fallback {
		fallback = " · bounded fallback"
	}
	s.Note(fmt.Sprintf("Context summary %s · %d in / %d out%s%s", protocol.FormatElapsed(k.ElapsedMS), k.InputTokens, k.OutputTokens, cache, fallback), now)
}
func (s *ClientState) route(k protocol.RouteEvent, now time.Time) {
	from := stringValue(s.Snapshot["route_role"])
	fromModel := stringValue(s.Snapshot["model"])
	to := "another route"
	if k.Role != nil {
		to = *k.Role
	}
	if from != "" && from != "none" {
		s.Note(fmt.Sprintf("Model moved from %s (%s) to %s (%s). The question was sent again.", from, fromModel, to, k.Model), now)
	} else {
		s.Note(fmt.Sprintf("Model moved to %s (%s). The question was sent again.", to, k.Model), now)
	}
	s.setSnapshotField("model", k.Model)
	if k.Provider != nil {
		s.setSnapshotField("provider", *k.Provider)
	}
	s.trackCacheRoute()
	if k.Role != nil {
		s.setSnapshotField("route_role", *k.Role)
	}
	if k.Thinking != nil {
		s.setSnapshotField("reasoning_effort", *k.Thinking)
	}
	s.setSnapshotField("compact_limit", nil)
	s.setSnapshotField("context_limit", nil)
	if k.ContextTokens == nil || *k.ContextTokens == 0 {
		return
	}
	window := *k.ContextTokens
	s.setSnapshotField("context_limit", window)
	policy := jsonObject(s.Snapshot["compact_policy"])
	percent, absolute, reserve := optionalPageUint(policy["percent"]), optionalPageUint(policy["absolute"]), optionalPageUint(policy["reserve"])
	if percent == nil || absolute == nil || reserve == nil {
		return
	}
	limit := uint64(math.MaxUint64)
	if *percent > 0 {
		product := uint64(math.MaxUint64)
		if window <= math.MaxUint64 / *percent {
			product = window * *percent
		}
		limit = product / 100
	}
	if *absolute > 0 {
		limit = min(limit, *absolute)
	}
	limit = min(limit, window-min(*reserve, window-1))
	s.setSnapshotField("compact_limit", limit)
}
func (s *ClientState) SteeringSent(id, text string) {
	marker := "steer:" + id
	for _, entry := range s.View.Entries {
		if entry.ToolID == marker {
			return
		}
	}
	s.View.Entries = append(s.View.Entries, Entry{Role: "steering", Text: Sanitize(text), ToolID: marker})
}
func signedContextDelta(current, previous uint64) int64 {
	if current >= previous {
		return int64(min(current-previous, uint64(math.MaxInt64)))
	}
	difference := previous - current
	if difference > uint64(math.MaxInt64) {
		return math.MinInt64
	}
	return -int64(difference)
}
func (s *ClientState) pushTimer(elapsedMS uint64) {
	output := uint64(0)
	if s.OutputTokens > s.InteractionOutputStart {
		output = s.OutputTokens - s.InteractionOutputStart
	}
	s.View.Push("timer", protocol.TimerBody(elapsedMS, protocol.TimerTokens{OutputTokens: output, ContextDelta: signedContextDelta(s.ContextTokens, s.InteractionContextStart)}))
}
func (s *ClientState) auxiliaryEvent(turn string, kind protocol.EventKind, now time.Time) bool {
	switch k := kind.(type) {
	case protocol.ContextCompactionEvent:
		s.contextCompaction(turn, k.Active, k.Stage, now)
	case protocol.CompactionReportEvent:
		s.compactionReport(turn, k, now)
	case protocol.RouteEvent:
		s.route(k, now)
	case protocol.RequestActivityEvent:
		if sameTurn(s.ActiveTurn, turn) {
			names := []string{"Waiting for model", "Thinking", "Retrying", "Switching Account", "Switching Model"}
			if int(k.Activity) < len(names) {
				s.Status = names[k.Activity]
			}
		}
	case protocol.ContextArchivedEvent:
		s.setSnapshotField("archived_through", k.Through)
		p := s.pager()
		if p.PromptID != nil && *p.PromptID <= k.Through {
			archived := true
			p.Archived = &archived
		}
	case protocol.SteeringAppliedEvent:
		s.Note("Steering "+k.ID+" applied", now)
		for i := range s.View.Entries {
			entry := &s.View.Entries[i]
			if entry.ToolID == "steer:"+k.ID {
				entry.Text = k.Text
				return true
			}
		}
		s.View.Push("steering", k.Text)
	case protocol.SteeringRejectedEvent:
		for i := range s.View.Entries {
			if s.View.Entries[i].ToolID == "steer:"+k.ID {
				s.View.Entries[i].Role = "error"
				break
			}
		}
		s.Note("Steering "+k.ID+" was not applied before the turn ended", now)
	case protocol.LocalBlockEvent:
		s.localBlock(k.Kind, k.Text)
	case protocol.JobCompletedEvent:
		if k.Job.SessionID == s.Session() {
			names := []string{"Running", "Succeeded", "Failed", "TimedOut", "Stalled", "Blocked", "Cancelled", "Interrupted"}
			status := "Unknown"
			if int(k.Job.Status) < len(names) {
				status = names[k.Job.Status]
			}
			s.Note("Job "+k.Job.ID+": "+status, now)
		}
	default:
		return false
	}
	return true
}

// Compact phases own their clocks independently of normal model turns.
func (s *ClientState) CompactionElapsed(now time.Time) time.Duration {
	started := s.ManualPhase.Started
	if started == nil {
		started = s.TurnPhase.Started
	}
	if started == nil {
		return 0
	}
	return max(now.Sub(*started), 0)
}
