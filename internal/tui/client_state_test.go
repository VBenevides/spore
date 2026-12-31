package tui

import (
	"encoding/json/jsontext"
	"math"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func stateEvent(t *testing.T, s *ClientState, turn string, kind protocol.EventKind, now time.Time) AppliedEvent {
	t.Helper()
	event := protocol.Event{Sequence: s.sequence + 1, Kind: kind}
	if turn != "" {
		event.TurnID = &turn
	}
	result, e := s.ApplyEvent(event, now)
	if e != nil {
		t.Fatal(e)
	}
	return result
}
func TestClientStateSnapshotsAndMetadata(t *testing.T) {
	var s ClientState
	now := time.Now()
	raw := jsontext.Value(`{"version":1,"state":{"session":"s","auto_resumed":true,"read_only_host":true,"read_only_reason":"policy\u001b[31m","provider":"p","model":"m","usage":{"input_tokens":9007199254740993},"messages":[{"role":"user","text":"old"}]}}`)
	if e := s.AcceptResult(raw, now); e != nil {
		t.Fatal(e)
	}
	if s.InputTokens != 9007199254740993 || len(s.Notes) != 2 || len(s.View.Entries) != 1 {
		t.Fatal(s.InputTokens, s.Notes, s.View.Entries)
	}
	if strings.ContainsRune(strings.Join(s.Notes, ""), '\x1b') {
		t.Fatal("unsafe notice")
	}
	if e := s.AcceptResult(raw, now); e != nil {
		t.Fatal(e)
	}
	if len(s.Notes) != 2 {
		t.Fatal("duplicate session notices")
	}
	s.Submitted("new", nil)
	stateEvent(t, &s, "t", protocol.TurnStartedEvent{}, now)
	stateEvent(t, &s, "t", protocol.ReasoningDeltaEvent{Text: "live thinking"}, now)
	if e := s.AcceptResult(raw, now); e != nil {
		t.Fatal(e)
	}
	if s.View.Entries[len(s.View.Entries)-1].Text != "live thinking" {
		t.Fatal("mid-turn snapshot erased live view")
	}
	stateEvent(t, &s, "t", protocol.TurnFinishedEvent{Text: "done", Status: "completed"}, now)
	s.Approval = &protocol.ApprovalRequest{Session: "s"}
	s.RunningJobs = 2
	s.ContextTokens = 40
	s.CacheReset = true
	if e := s.AcceptResult(jsontext.Value(`{"session":"other","provider":"q","model":"n","messages":[{"role":"assistant","text":"different"}]}`), now); e != nil {
		t.Fatal(e)
	}
	if s.Approval != nil || s.RunningJobs != 0 || s.ContextTokens != 0 || s.CacheReset || len(s.View.Entries) != 1 || s.View.Entries[0].Text != "different" {
		t.Fatal("session state leaked")
	}
	for range 50 {
		s.Note("note", now)
	}
	if len(s.Notes) != 20 || s.ExpireNotices(now.Add(9*time.Second)) || !s.ExpireNotices(now.Add(10*time.Second)) || s.ExpireNotices(now.Add(11*time.Second)) {
		t.Fatal("notice bounds/deadline")
	}
}
func TestClientStateTurnIdentityAndRecovery(t *testing.T) {
	var s ClientState
	now := time.Now()
	s.Submitted("q", nil)
	stateEvent(t, &s, "main", protocol.TurnStartedEvent{}, now)
	if !s.Busy || !sameTurn(s.ActiveTurn, "main") || !s.Activity.Started() {
		t.Fatal("missing activity")
	}
	if e := s.BeginSideTurn("side-session", "side"); e != nil {
		t.Fatal(e)
	}
	if e := s.BeginSideTurn("another-session", "another"); e == nil {
		t.Fatal("replaced live side turn")
	}
	stateEvent(t, &s, "side", protocol.TurnStartedEvent{}, now)
	stateEvent(t, &s, "side", protocol.TextDeltaEvent{Text: "private side answer"}, now)
	result := stateEvent(t, &s, "side", protocol.TurnFinishedEvent{Text: "side done", Status: "completed"}, now)
	if result.Terminal == nil || result.Terminal.Primary || !s.Busy || !sameTurn(s.ActiveTurn, "main") {
		t.Fatal(result)
	}
	for _, entry := range s.View.Entries {
		if strings.Contains(s.View.EntryText(entry), "side") {
			t.Fatal("side output leaked into primary view")
		}
	}
	before := len(s.View.Entries)
	result = stateEvent(t, &s, "unrelated", protocol.TurnFinishedEvent{Text: "failed elsewhere", Status: "failed"}, now)
	if result.Terminal.Primary || !s.Busy || len(s.View.Entries) != before {
		t.Fatal("unrelated failure ended main turn")
	}
	result = stateEvent(t, &s, "main", protocol.TurnFinishedEvent{Text: "main answer", Status: "completed"}, now.Add(time.Second))
	if !result.Terminal.Primary || s.Busy || s.ActiveTurn != nil {
		t.Fatal(result)
	}
	var reattached ClientState
	stateEvent(t, &reattached, "recovered", protocol.TextDeltaEvent{Text: "stream"}, now)
	if !reattached.Busy || !sameTurn(reattached.ActiveTurn, "recovered") {
		t.Fatal("reattach failed")
	}
	stateEvent(t, &reattached, "recovered", protocol.TurnElapsedEvent{ElapsedMS: math.MaxUint64}, now)
	if reattached.Activity.Elapsed(now) != time.Duration(math.MaxInt64) {
		t.Fatal("overflowing server time")
	}
	stateEvent(t, &reattached, "recovered", protocol.PromptWithdrawnEvent{}, now)
	if reattached.Busy || reattached.Status != "Cancelled" {
		t.Fatal("withdrawal")
	}
}
func TestClientStateApprovalPrivacyUsageAndDeferredEvents(t *testing.T) {
	var s ClientState
	now := time.Now()
	if e := s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"s"}}`), now); e != nil {
		t.Fatal(e)
	}
	secret := "credential SECRET"
	risk := "high"
	request := protocol.ApprovalRequest{Session: "s", ID: "id", Name: "bash", Risk: &risk, Arguments: jsontext.Value(`{"command":"credential SECRET"}`), Reasons: []string{secret}, Operations: []string{secret}}
	stateEvent(t, &s, "t", protocol.ToolApprovalRequestedEvent{Request: request}, now)
	if s.Approval == nil || s.ApprovalCursor != 0 || strings.Contains(strings.Join(s.Notes, ""), secret) {
		t.Fatal("approval privacy")
	}
	request.Session = "another"
	request.ID = "wrong"
	stateEvent(t, &s, "t", protocol.ToolApprovalRequestedEvent{Request: request}, now)
	if s.Approval.ID != "id" {
		t.Fatal("cross-session approval")
	}
	stateEvent(t, &s, "", protocol.UsageEvent{InputTokens: math.MaxUint64, OutputTokens: math.MaxUint64, CacheReadTokens: 3}, now)
	stateEvent(t, &s, "", protocol.UsageEvent{InputTokens: 2, OutputTokens: 3}, now)
	if s.InputTokens != math.MaxUint64 || s.OutputTokens != math.MaxUint64 {
		t.Fatal("usage overflow")
	}
	result := stateEvent(t, &s, "t", protocol.ExecStartedEvent{ID: "exec-1", Command: "echo one"}, now)
	if !result.Handled || len(s.Execs) != 1 || s.Execs[0].Text != "exec $ echo one\n· running" {
		t.Fatal("reader-local exec event not owned", result, s.Execs)
	}
	duplicate, e := s.ApplyEvent(protocol.Event{Sequence: s.sequence, Kind: protocol.NoticeEvent{Message: "duplicate"}}, now)
	if e != nil || duplicate.Accepted {
		t.Fatal(duplicate, e)
	}
	question := protocol.Question{ID: "q", SessionID: "s", Text: "choose", Options: []string{"one"}}
	stateEvent(t, &s, "", protocol.QuestionStateEvent{SessionID: "s", Question: &question}, now)
	if s.Question == nil {
		t.Fatal("valid question missing")
	}
	question.SessionID = "other"
	_, e = s.ApplyEvent(protocol.Event{Sequence: s.sequence + 1, Kind: protocol.QuestionStateEvent{SessionID: "s", Question: &question}}, now)
	if e == nil {
		t.Fatal("question identity mismatch accepted")
	}
}
