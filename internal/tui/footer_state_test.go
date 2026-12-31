package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

const metricsSnapshot = `{"isolation":{"backend":"none","filesystem":false},"mode":"exec","provider":"codex","model":"gpt-5","workspace":"/work/project","context_used":15000,"context_limit":128000,"context_percent":11.71875,"cost_usd":0.0123,"quota":{"remaining_percent":25}}`

func metricsFooter(t *testing.T) *ClientState {
	state := footerState(t, metricsSnapshot)
	state.Ready = true
	state.InputTokens, state.OutputTokens, state.CacheReadTokens, state.CacheWriteTokens = 970, 109, 15000, 2000
	return state
}

func TestFooterNeverShowsSnapshotSecrets(t *testing.T) {
	state := metricsFooter(t)
	state.Snapshot["api_key"] = jsontext.Value(`"sk-live-secret-value"`)
	state.Snapshot["endpoint"] = jsontext.Value(`"https://secret.example.test/v1"`)
	state.Snapshot["auth"] = jsontext.Value(`{"token":"Bearer top-secret"}`)
	state.Snapshot["usage"] = jsontext.Value(`{"input_tokens":970,"output_tokens":109,"cache_read_tokens":15000,"cache_write_tokens":2000}`)
	state.Preferences.StatusPreset = StatusFull
	text := strings.Join(FooterRows(state, 500, time.Now()), "\n")
	if strings.Contains(text, "sk-live") || strings.Contains(text, "Bearer") || strings.Contains(text, "secret.example") || !strings.Contains(text, "CH 83%") || !strings.Contains(text, "R15k W2k") {
		t.Fatal(text)
	}
}

func TestFooterSanitizesControlsAndNeverWraps(t *testing.T) {
	state := footerState(t, `{"isolation":{"backend":"none","filesystem":false},"mode":"act\nPLAN","provider":"provider\u001b[31m","model":"model\nINJECT","workspace":"/work/\u001b[31mproject","session":"session\nname"}`)
	state.Ready = true
	for _, width := range []int{20, 40, 80, 120} {
		for _, row := range FooterRows(state, width, time.Now()) {
			if DisplayWidth(row) > width || strings.ContainsAny(row, "\n\x1b") {
				t.Fatalf("%d %q", width, row)
			}
		}
	}
}

func TestFooterServiceGlyphFollowsTheClock(t *testing.T) {
	state := metricsFooter(t)
	state.RunningServices = 1
	status := func(at time.Time) string {
		rows := FooterRows(state, 160, at)
		return rows[len(rows)-1]
	}
	first := status(spinnerOrigin)
	if !strings.Contains(first, "◐") || !strings.Contains(first, "Services (1/5)") || first != status(spinnerOrigin) || first == status(spinnerOrigin.Add(SpinnerPhase)) {
		t.Fatal(first)
	}
	state.RunningServices = 0
	if stopped := status(spinnerOrigin); strings.Contains(stopped, "◐") || !strings.Contains(stopped, SpinnerStopped+" Services (0/5)") {
		t.Fatal(stopped)
	}
}

// An idle footer waits, and a finished tool reads git again soon.
func TestFooterToolEndReadsGitAgainSoon(t *testing.T) {
	state := footerState(t, `{"workspace":`+stringQuote(t, t.TempDir())+`}`)
	state.Ready = true
	limit := time.Now().Add(10 * time.Second)
	for !state.RefreshFooterGit(time.Now()) {
		if time.Now().After(limit) {
			t.Fatal("footer worker did not finish")
		}
		time.Sleep(time.Millisecond)
	}
	wait := func() time.Duration {
		now := time.Now()
		return state.FooterGitDeadline(now).Sub(now)
	}
	if wait() <= 30*time.Second {
		t.Fatal("idle wait", wait())
	}
	stateEvent(t, state, "", protocol.ToolFinishedEvent{ID: "tool"}, time.Now())
	if wait() > 750*time.Millisecond {
		t.Fatal("wait after a tool", wait())
	}
}

func TestHintFollowsTheState(t *testing.T) {
	a, _ := testApp(t)
	idle := "Enter send · Shift+Enter newline · / commands · Ctrl+O details"
	if a.hint() != idle {
		t.Fatal(a.hint())
	}
	a.state.Busy = true
	if a.hint() != "Esc cancel · send: steer · Alt+Enter steer · Ctrl+O details" {
		t.Fatal(a.hint())
	}
	a.enter("/send-queue always")
	if a.hint() != "Esc cancel · send: queue · Alt+Enter steer · Ctrl+O details" {
		t.Fatal(a.hint())
	}
	a.state.Queued = []QueuedPrompt{{Text: "follow-up"}}
	if !strings.Contains(a.hint(), "Alt+Up edit queue · Ctrl+O details") {
		t.Fatal(a.hint())
	}
	a.state.Busy, a.state.TranscriptScroll = false, 2
	if !strings.HasPrefix(a.hint(), "PgDn latest") || !strings.Contains(a.hint(), "Alt+Up edit queue") {
		t.Fatal(a.hint())
	}
	a.state.Queued, a.state.TranscriptScroll = nil, 0
	a.state.Ready, a.state.Status = false, "Connecting to server"
	if a.hint() != "Connecting to server" {
		t.Fatal(a.hint())
	}
	a.state.Status = ""
	if a.hint() != idle {
		t.Fatal(a.hint())
	}
	if narrow := fitText(a.hint(), 20); DisplayWidth(narrow) > 20 || !strings.HasSuffix(narrow, "...") || fitText(a.hint(), 0) != "" {
		t.Fatal(narrow)
	}
}

func TestHintOfMenus(t *testing.T) {
	a, _ := testApp(t)
	a.enter("/login")
	if a.picker == nil || a.hint() != "↑↓ move · Enter select · Esc back" {
		t.Fatal(a.hint())
	}
	a.picker = nil
	a.login = &loginForm{url: "https://example.test/device"}
	if a.hint() != "O open · X copy · Esc cancel" {
		t.Fatal(a.hint())
	}
	a.login = nil
	a.settings = &settingsWindow{}
	if a.hint() != "" {
		t.Fatal(a.hint())
	}
}
