package tui

import (
	"encoding/json/jsontext"
	"math"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestClientCompactionIsolationAndCancellation(t *testing.T) {
	var s ClientState
	now := time.Now()
	stage := "preparing"
	s.Submitted("q", nil)
	stateEvent(t, &s, "t", protocol.TurnStartedEvent{}, now)
	stateEvent(t, &s, "", protocol.ContextCompactionEvent{Active: true, Stage: &stage}, now)
	stateEvent(t, &s, "t", protocol.ContextCompactionEvent{Active: true}, now)
	if !s.IsCompacting() || s.CompactionStage() == nil || *s.CompactionStage() != stage {
		t.Fatal("manual stage priority")
	}
	stateEvent(t, &s, "other", protocol.ContextCompactionEvent{Active: false}, now)
	if s.TurnPhase.Started == nil {
		t.Fatal("unrelated phase stopped compaction")
	}
	stateEvent(t, &s, "t", protocol.TurnFinishedEvent{Status: "completed"}, now.Add(time.Second))
	if s.Busy || !s.IsCompacting() || s.TurnPhase.Started != nil || s.Status != "Compacting context" {
		t.Fatal("manual compaction lost with turn")
	}
	var guard CancelGuard
	if s.ComposerEscape(&guard, 0) || !s.CancelPrompt || !s.ComposerEscape(&guard, 2000) {
		t.Fatal("compaction cancel guard")
	}
	s.RequestCancellation()
	if !s.CancellationRequested || s.CancelPrompt {
		t.Fatal("request state")
	}
	if elapsed := s.CompactionElapsed(now.Add(2 * time.Second)); elapsed != 2*time.Second {
		t.Fatal(elapsed)
	}
	s.CompactionAnswered()
	if s.IsCompacting() || s.CanCancel() || s.CancellationRequested {
		t.Fatal("manual response cleanup")
	}
	if s.ComposerEscape(&guard, 3000) || s.CancelPrompt {
		t.Fatal("idle cancellation")
	}
	s.Disconnected(now)
	if s.Status != "Disconnected" || s.Approval != nil {
		t.Fatal("disconnect")
	}
}
func TestClientRouteAndCompactionPolicy(t *testing.T) {
	var s ClientState
	now := time.Now()
	if e := s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"s","provider":"p","model":"old","route_role":"plan","compact_policy":{"percent":80,"absolute":700,"reserve":100},"usage":{"input_tokens":3}}}`), now); e != nil {
		t.Fatal(e)
	}
	provider, role, thinking := "q", "code", "high"
	window := uint64(1000)
	stateEvent(t, &s, "", protocol.RouteEvent{Provider: &provider, Model: "new", Role: &role, Thinking: &thinking, ContextTokens: &window}, now)
	if snapshotUint(s.Snapshot["compact_limit"]) != 700 || snapshotUint(s.Snapshot["context_limit"]) != 1000 || !s.CacheReset || s.CacheRoute != "q/new" || !strings.Contains(s.Notes[len(s.Notes)-1], "plan (old) to code (new)") {
		t.Fatal(s.Snapshot, s.Notes)
	}
	stateEvent(t, &s, "", protocol.RouteEvent{Model: "unknown-window"}, now)
	if string(s.Snapshot["compact_limit"]) != "null" || string(s.Snapshot["context_limit"]) != "null" {
		t.Fatal("stale route hints")
	}
	stateEvent(t, &s, "", protocol.CompactionReportEvent{ElapsedMS: 1000, InputTokens: 3, OutputTokens: 4, CacheReadTokens: 2, Fallback: true}, now)
	if !strings.Contains(s.Notes[len(s.Notes)-1], "00h 00m 01s · 3 in / 4 out · cache read 2 · bounded fallback") {
		t.Fatal(s.Notes)
	}
	if signedContextDelta(math.MaxUint64, 0) != math.MaxInt64 || signedContextDelta(0, math.MaxUint64) != math.MinInt64 {
		t.Fatal("timer context overflow")
	}
}
func TestClientSteeringAndTimer(t *testing.T) {
	var s ClientState
	now := time.Now()
	s.Submitted("q", nil)
	stateEvent(t, &s, "t", protocol.TurnStartedEvent{}, now)
	s.SteeringSent("id", "draft")
	stateEvent(t, &s, "t", protocol.SteeringAppliedEvent{ID: "id", Text: "applied"}, now)
	if len(s.View.Entries) != 3 || s.View.Entries[2].Text != "applied" {
		t.Fatal("duplicate steering echo")
	}
	stateEvent(t, &s, "t", protocol.SteeringRejectedEvent{ID: "id"}, now)
	if s.View.Entries[2].Role != "error" {
		t.Fatal("steering rejection")
	}
	stateEvent(t, &s, "", protocol.LocalBlockEvent{Kind: "job", Text: "safe\x1b[31m"}, now)
	if strings.ContainsRune(s.View.Entries[len(s.View.Entries)-1].Text, '\x1b') {
		t.Fatal("unsafe local block")
	}
	id, elapsed := uint64(1), uint64(2000)
	stateEvent(t, &s, "t", protocol.TurnFinishedEvent{Status: "failed", PromptID: &id, ElapsedMS: &elapsed}, now)
	if s.View.Entries[len(s.View.Entries)-1].Role != "timer" {
		t.Fatal("missing failed-turn timer")
	}
}
