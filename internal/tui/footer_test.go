package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

func footerState(t *testing.T, snapshot string) *ClientState {
	t.Helper()
	var raw map[string]jsontext.Value
	if err := json.Unmarshal([]byte(snapshot), &raw); err != nil {
		t.Fatal(err)
	}
	return &ClientState{Snapshot: raw, Preferences: DefaultPreferences()}
}

func TestFooterSegmentsAndPresets(t *testing.T) {
	if got, ok := ParseSegment("CACHE-HIT"); !ok || got != SegmentCacheHit {
		t.Fatal("alias", got, ok)
	}
	if got, ok := ParseSegment("model"); !ok || got.String() != "model" {
		t.Fatal("model", got, ok)
	}
	if _, ok := ParseSegment("unknown"); ok {
		t.Fatal("unknown segment accepted")
	}
	segments := SanitizeSegmentNames([]string{"cost", "mode", "tokens", "mode", "rate", "provider"})
	want := []Segment{SegmentMode, SegmentProvider, SegmentTokens, SegmentRate, SegmentCost}
	if len(segments) != len(want) {
		t.Fatal(segments)
	}
	for i := range want {
		if segments[i] != want[i] {
			t.Fatal("canonical order", segments)
		}
	}
	for i, name := range []string{"compact", "full", "minimal", "custom"} {
		preset, ok := ParseStatusPreset(" " + strings.ToUpper(name))
		if !ok || int(preset) != i || preset.String() != name {
			t.Fatal(name, preset, ok)
		}
	}
	if len(ActiveSegments(StatusCustom, nil)) != 2 {
		t.Fatal("empty custom must fall back to minimal")
	}
	if got := ActiveSegments(StatusCustom, []Segment{SegmentCost, SegmentMode}); len(got) != 2 || got[0] != SegmentMode || got[1] != SegmentCost {
		t.Fatal(got)
	}
	if len(ActiveSegments(StatusFull, nil)) != len(allSegments) || len(ActiveSegments(StatusCompact, nil)) != len(compactSegments) {
		t.Fatal("preset segment counts")
	}
}

func TestFooterContextCacheAndFloats(t *testing.T) {
	if got := footerFit("hello world", 8); got != "hello..." {
		t.Fatal("fit", got)
	}
	if footerFit("hello", 1) != "." || footerFit("hello", 2) != ".." || footerFit("hello", 0) != "" {
		t.Fatal("narrow fit")
	}
	if got := contextBar(0, 8); got != "[░░░░░░░░]" {
		t.Fatal(got)
	}
	if got := contextBar(0.1, 8); got != "[█░░░░░░░]" {
		t.Fatal("any positive fills one", got)
	}
	if got := contextBar(100, 2); got != "[██]" || contextBar(150, 2) != "[██]" || contextBar(-5, 2) != "[░░]" {
		t.Fatal("clamps", got)
	}
	if footerPercent(0.5) != "<1%" || footerPercent(0) != "0%" || footerPercent(12.6) != "13%" {
		t.Fatal("percent")
	}
	state := footerState(t, `{"context_used":250,"context_limit":1000,"compact_limit":64000,"context_estimated":true,"cost_usd":0.005}`)
	fields := contextFields(state, state.Snapshot)
	if len(fields) != 3 || !strings.Contains(fields[0], "ctx ~250/1k (64k) [██░░░░░░] 25%") || !strings.Contains(fields[1], "25%") || fields[2] != "ctx ~25%" {
		t.Fatal(fields)
	}
	state.ContextTokens = 900
	if fields := contextFields(state, state.Snapshot); !strings.Contains(fields[0], "900/1k") {
		t.Fatal("live context wins", fields)
	}
	if got, ok := costField(state.Snapshot); !ok || got != "<$0.01" {
		t.Fatal(got, ok)
	}
	if percent, ok := CacheHitPercent(100, 50, 200); !ok || percent != 29 {
		t.Fatal(percent, ok)
	}
	if _, ok := CacheHitPercent(0, 0, 100); ok {
		t.Fatal("no cache data")
	}
	if _, ok := CacheHitPercent(100, 0, 0); !ok {
		t.Fatal("only cached read is data")
	}
	if percent, ok := CacheHitPercent(1000, 1000, 0); !ok || percent != 50 {
		t.Fatal("clamp percent", percent)
	}
	for percent, token := range map[uint64]Token{0: TokenError, 70: TokenError, 71: TokenWarning, 90: TokenWarning, 91: TokenEmerald} {
		p := percent
		if CacheHitToken(&p) != token {
			t.Fatal(percent, token)
		}
	}
	if CacheHitToken(nil) != TokenMuted {
		t.Fatal("nil cache hit")
	}
	state = footerState(t, `{"provider":"p","model":"m","usage":{"input_tokens":10}}`)
	state.InputTokens, state.CacheReadTokens, state.CacheWriteTokens = 10, 100, 10
	state.CacheBase = [3]uint64{100, 10, 10}
	if field, ok := cacheHitField(state); ok {
		t.Fatal("empty route cache must not show made-up zero", field)
	}
	state.CacheReset = true
	if field, ok := cacheHitField(state); !ok || field != "CH -%" {
		t.Fatal(field, ok)
	}
	if field, ok := cacheField(state); !ok || field != "R100 W10" {
		t.Fatal(field, ok)
	}
	state = footerState(t, `{"context_used":0,"context_limit":1000}`)
	if fields := contextFields(state, state.Snapshot); len(fields) != 3 || !strings.Contains(fields[0], "0/1k") || fields[2] != "ctx 0%" {
		t.Fatal("zero context", fields)
	}
}

func TestFooterQuotaAndUsageCache(t *testing.T) {
	five, week, month := uint8(60), uint8(30), uint8(10)
	accounts := []protocol.UsageAccount{{Provider: "p", AccountID: "a1", Active: true, Quota: protocol.AccountQuota{
		FiveHour: &protocol.QuotaWindow{RemainingPercent: five},
		Weekly:   &protocol.QuotaWindow{RemainingPercent: week},
		Monthly:  &protocol.QuotaWindow{RemainingPercent: month},
	}}}
	if active := ActiveQuotaFromAccounts(accounts, "p", ""); active == nil || active.AccountID != "a1" || active.Quota.Monthly == nil {
		t.Fatal(active)
	}
	if active := ActiveQuotaFromAccounts(accounts, "p", "a2"); active != nil {
		t.Fatal("wrong account must not inherit quota")
	}
	if active := ActiveQuotaFromAccounts(accounts, "", ""); active != nil {
		t.Fatal("empty provider")
	}
	state := footerState(t, `{"provider":"p","account":"a1","quota":{"remaining_percent":80}}`)
	state.RememberQuota(accounts)
	if state.Quota == nil || state.Quota.AccountID != "a1" {
		t.Fatal(state.Quota)
	}
	if field, ok := quotaField(state, false); !ok || field != "5h 60% · 7d 30%" {
		t.Fatal(field, ok)
	}
	if field, ok := quotaField(state, true); !ok || field != "5h 60% | 7d 30%" {
		t.Fatal("ascii", field, ok)
	}
	if quotaColor(state) != TokenEmerald {
		t.Fatal("quota color")
	}
	accounts[0].Quota.FiveHour.RemainingPercent = 15
	state.RememberQuota(accounts)
	if quotaColor(state) != TokenWarning {
		t.Fatal("warning quota")
	}
	accounts[0].Quota.FiveHour.RemainingPercent = 5
	state.RememberQuota(accounts)
	if quotaColor(state) != TokenError {
		t.Fatal("urgent quota")
	}
	accounts[0].Quota.FiveHour.RemainingPercent = 60
	// The snapshot account yields to a sibling: cached windows are stale.
	state.Snapshot["account"] = jsontext.Value(`"a2"`)
	if field, ok := quotaField(state, false); !ok || field != "quota 80%" {
		t.Fatal("stale live quota leaked", field, ok)
	}
	if quotaColor(state) != TokenEmerald {
		t.Fatal("fallback snapshot color")
	}
	// A reply without windows keeps the previously known windows.
	state.Snapshot["account"] = jsontext.Value(`"a1"`)
	state.RememberQuota([]protocol.UsageAccount{{Provider: "p", AccountID: "a1", Active: true}})
	if state.Quota == nil || state.Quota.Quota.FiveHour == nil || state.Quota.Quota.Monthly == nil {
		t.Fatal("missing window erased cache", state.Quota)
	}
	reason := "network down"
	state.RememberQuota([]protocol.UsageAccount{{Provider: "p", AccountID: "a1", Active: true, QuotaError: &reason}})
	state.Snapshot["account"] = jsontext.Value(`"a1"`)
	// Known windows still win over an old error.
	if field, _ := quotaField(state, false); field != "5h 5% · 7d 30%" {
		t.Fatal(field)
	}
	state.UsageAccounts = nil
	state.SelectQuota()
	state = footerState(t, `{"provider":"p","quota":{"remaining_percent":0}}`)
	state.Quota = &ActiveQuota{Provider: "p", AccountID: "a1", Error: &reason}
	if field, ok := quotaField(state, false); !ok || field != "quota unavailable: network down" {
		t.Fatal(field, ok)
	}
	for percent, token := range map[uint8]Token{5: TokenError, 6: TokenWarning, 20: TokenWarning, 21: TokenEmerald} {
		p := percent
		if QuotaToken(&p) != token {
			t.Fatal(percent, token)
		}
	}
	if QuotaToken(nil) != TokenMuted {
		t.Fatal("nil quota")
	}
}

func TestFooterRowsBadgesMetricsAndOrdering(t *testing.T) {
	t.Setenv("HOME", "/home/u")
	now := time.Now()
	state := footerState(t, `{
		"workspace":"/home/u/proj",
		"provider":"openai","model":"gpt-5","mode":"exec","reasoning_effort":"high",
		"approval_policy":"lax","adhd":true,"yolo":false,
		"delegation":{"enabled":false,"max_subagents":4,"agents":[{"status":"running"}]},
		"session":"session-abcdefghijklmnopqrstuvwxyz-abcdefghijklmnopqrstuvwxyz-extra-long",
		"quota":{"remaining_percent":40},
		"context_used":500,"context_limit":1000,"context_percent":50,
		"cost_usd":1.25,
		"isolation":{"filesystem":false,"backend":"landlock"}
	}`)
	state.Activity.Start(now.Add(-2 * time.Second))
	state.InputTokens, state.OutputTokens = 200, 100
	state.CacheReadTokens, state.CacheWriteTokens = 100, 50
	rows := FooterRows(state, 200, now)
	if len(rows) != 3 {
		t.Fatal("rows", rows)
	}
	if rows[0] != "UNSANDBOXED ~/proj" {
		t.Fatal("location", rows[0])
	}
	// Quota rides with model identity on the left; right metrics follow in
	// configured order. Cache hit is derived from route usage buckets.
	metric := rows[1]
	for _, want := range []string{"openai/gpt-5 high", "quota 40%", "CH 29%", "ctx 500/1k [████░░░░] 50%", "↑200/150 ↓100", "50.0 t/s", "$1.25"} {
		if !strings.Contains(metric, want) {
			t.Fatal("metric missing", want, metric)
		}
	}
	// Low hit rate is red; quota at 40% is healthy emerald.
	pieces := StyledFooterRows(state, 120, now)[1].pieces
	foundHit, foundQuota := false, false
	for _, piece := range pieces {
		if piece.text == "CH 29%" && piece.token == TokenError {
			foundHit = true
		}
		if piece.text == "quota 40%" && piece.token == TokenEmerald {
			foundQuota = true
		}
	}
	if !foundHit || !foundQuota {
		t.Fatal("metric colors", pieces)
	}
	status := rows[2]
	for _, want := range []string{"🔧 EXEC", "🛡 approval lax", "⚡ ADHD ON", "🤖 Sub-agents: OFF", "💼 Jobs (0/10)", "○ Services (0/5)", "session session-"} {
		if !strings.Contains(status, want) {
			t.Fatal("status missing", want, status)
		}
	}
	if !strings.Contains(status, "session session-abcdefghij") || strings.Contains(status, "extra-long") {
		t.Fatal("session must be bounded to 64 chars", status)
	}
	// Styled pieces concatenate to the plain rows at every width.
	for _, width := range []int{20, 40, 80, 120, 200} {
		styled := StyledFooterRows(state, width, now)
		plain := FooterRows(state, width, now)
		if len(styled) != len(plain) {
			t.Fatal("styled row count", width)
		}
		for i := range styled {
			if pieceText(styled[i].pieces) != styled[i].text {
				t.Fatal("pieces do not align", width, i, styled[i])
			}
			if styled[i].text != plain[i] {
				t.Fatal("styled differs from plain", width, i, styled[i].text, plain[i])
			}
			if DisplayWidth(styled[i].text) > width {
				t.Fatal("row wraps", width, i, styled[i].text)
			}
		}
	}
	// Counts use green/red spans with a muted separator.
	state.Preferences.Colors = false
	styled := StyledFooterRows(state, 60, now)
	if !strings.Contains(styled[0].text, "UNSANDBOXED") || styled[0].pieces[0].token != TokenWarning {
		t.Fatal("warning location", styled[0])
	}
	if got := FooterDataRows(state); got != 3 || FooterDataRowsAt(state, 23) != 2 || FooterDataRowsAt(state, 24) != 3 {
		t.Fatal("data rows", got, FooterDataRowsAt(state, 23), FooterDataRowsAt(state, 24))
	}
	state.Preferences.FooterDetails = false
	if got := FooterDataRows(state); got != 2 || len(FooterRows(state, 120, now)) != 2 {
		t.Fatal("no details rows", got)
	}
}

func TestFooterStatusDegradationAndModes(t *testing.T) {
	now := time.Now()
	state := footerState(t, `{"mode":"plan","yolo":false,"approval_policy":"off","adhd":true,"delegation":{"enabled":true,"max_subagents":4,"agents":[{"status":"running"},{"status":"running"}]},"session":"s1"}`)
	state.RunningJobs, state.RunningServices = 3, 1
	status := FooterRowsASCII(state, 200, now)[2]
	for _, want := range []string{"[PLAN]", "[approval off]", "[ADHD ON]", "[SUB ON 2/4]", "[JOBS 3/10]", "[SERVICES 1/5]", "[session s1]"} {
		if !strings.Contains(status, want) {
			t.Fatal(want, status)
		}
	}
	// Width under 40 uses portable labels even with color enabled.
	state.Preferences.Colors = true
	theme := CurrentTheme(true)
	row := statusRender(state, 38, theme.ASCII, now)
	if strings.Contains(row.text, "🤖") {
		t.Fatal("emoji on narrow terminal", row.text)
	}
	// Narrow widths drop session first and never truncate a badge.
	for width := 1; width < 80; width++ {
		row := statusRender(state, width, true, now)
		if DisplayWidth(row.text) > width {
			t.Fatal("status width", width, row.text)
		}
		if strings.Contains(row.text, "[session") && width < 30 {
			t.Fatal("session badge displaced higher-priority badges", width, row.text)
		}
	}
	// Only mode fits in a tiny width: one badge that cannot fit is omitted.
	row = statusRender(state, 6, true, now)
	if row.text != "[PLAN]" {
		t.Fatal("single badge omission", row.text)
	}
	row = statusRender(state, 2, true, now)
	if row.text != "" {
		t.Fatal("nothing fits", row.text)
	}
	// Yolo and read-only own the mode slot.
	state = footerState(t, `{"mode":"exec","yolo":true,"read_only_host":true}`)
	if row := statusRender(state, 80, false, now); !strings.Contains(row.text, "🔥 YOLO") || strings.Contains(row.text, "READ-ONLY") {
		t.Fatal("yolo precedence", row.text)
	}
	state = footerState(t, `{"mode":"exec","yolo":false,"read_only_host":true}`)
	if row := statusRender(state, 80, true, now); !strings.Contains(row.text, "[READ-ONLY]") || strings.Contains(row.text, "[EXEC]") {
		t.Fatal("read-only precedence", row.text)
	}
	// Glyph is dropped before the service count on narrow colorful rows.
	state = footerState(t, `{"mode":"exec","delegation":{"enabled":true},"session":"s1"}`)
	state.RunningServices = 2
	withGlyph := statusBadges(state, false, now, true)
	without := statusBadges(state, false, now, false)
	if !strings.Contains(joinedPieceText(withGlyph, footerSeparatorText), "Services (2/5)") || strings.Contains(joinedPieceText(without, footerSeparatorText), "○") {
		t.Fatal("glyph handling")
	}
	state.RunningServices = 0
	if badge := servicesBadge(state, false, now, true); !strings.HasPrefix(badge.text, SpinnerStopped+" Services") {
		t.Fatal("stopped glyph", badge)
	}
	// No model selected uses the explicit placeholder instead of faking one.
	state = footerState(t, `{}`)
	state.Preferences.Colors = false
	if metric := FooterRows(state, 80, now)[1]; !strings.Contains(metric, "no model selected") {
		t.Fatal("placeholder", metric)
	}
}

func TestFooterMetricBudgetAndReasoningFallbacks(t *testing.T) {
	now := time.Now()
	state := footerState(t, `{"provider":"p","model":"m","reasoning_efforts":["low","high"],"context_used":500,"context_limit":1000,"cost_usd":2}`)
	state.CacheReadTokens, state.CacheWriteTokens = 10, 5
	state.Preferences.StatusPreset = StatusCustom
	state.Preferences.StatusSegments = []Segment{SegmentModel, SegmentQuota, SegmentCache, SegmentCtx, SegmentTokens, SegmentCost}
	metric := FooterRowsASCII(state, 80, now)[1]
	if !strings.Contains(metric, "p/m default") || !strings.Contains(metric, "R10 W5") {
		t.Fatal("reasoning default and cache", metric)
	}
	// Missing reasoning stays unlabeled.
	state = footerState(t, `{"provider":"p","model":"m"}`)
	if metric := FooterRowsASCII(state, 80, now)[1]; strings.Contains(metric, "default") || !strings.Contains(metric, "p/m") {
		t.Fatal("missing reasoning", metric)
	}
	// Provider-only selection omits the model.
	state.Preferences.StatusPreset = StatusCustom
	state.Preferences.StatusSegments = []Segment{SegmentProvider}
	if metric := FooterRowsASCII(state, 80, now)[1]; metric != "p" {
		t.Fatal("provider only", metric)
	}
	// A field that does not fit is skipped, so later compact segments remain.
	state.Preferences.StatusSegments = []Segment{SegmentMode, SegmentModel, SegmentCtx, SegmentTokens, SegmentCost}
	state.Preferences.StatusPreset = StatusCustom
	state.Snapshot["cost_usd"] = jsontext.Value(`5.00`)
	state.InputTokens, state.OutputTokens = 1000, 1000
	wide := statusRight(state, state.Snapshot, now, []Segment{SegmentCtx, SegmentTokens, SegmentCost}, 100, true, "", false)
	if !strings.Contains(wide, "↑1k/0 ↓1k") || !strings.Contains(wide, "$5.00") {
		t.Fatal("wide right", wide)
	}
	tight := statusRight(state, state.Snapshot, now, []Segment{SegmentCtx, SegmentTokens, SegmentCost}, 8, true, "", false)
	if tight != "$5.00" {
		t.Fatal("tight should skip missing ctx and tokens and keep cost", tight)
	}
	// Previews use local draft preferences, not the live saved snapshot.
	state = footerState(t, `{"provider":"p","model":"m"}`)
	prefs := DefaultPreferences()
	prefs.FooterDetails = false
	preview := PreviewFooterRows(state, prefs, 60, now)
	if len(preview) != 2 {
		t.Fatal("preview details", len(preview))
	}
	// status_left badges precede identity and separators stay aligned.
	state.Snapshot["route_role"] = jsontext.Value(`"fallback"`)
	state.Snapshot["reasoning_effort"] = jsontext.Value(`"low"`)
	parts := statusLeftParts(state, []Segment{SegmentModel}, true, "", false)
	if text := pieceText(parts); text != "[F] fallback | p/m low" {
		t.Fatal("ascii left pieces", text)
	}
	parts = statusLeftParts(state, []Segment{SegmentModel}, false, "", false)
	if text := pieceText(parts); text != "⚡ fallback · p/m low" {
		t.Fatal("left pieces", text)
	}
}

func TestFooterWorkspaceAndSessionCleaning(t *testing.T) {
	t.Setenv("HOME", "/home/u/")
	state := footerState(t, `{"workspace":"/home/u","session":" a\n b "}`)
	if workspace, ok := footerWorkspace(state.Snapshot); !ok || workspace != "~" {
		t.Fatal(workspace, ok)
	}
	state.Snapshot["workspace"] = jsontext.Value(`"/home/user"`)
	if workspace, ok := footerWorkspace(state.Snapshot); !ok || workspace != "/home/user" {
		t.Fatal("similar home prefix", workspace)
	}
	if session, ok := sessionField(state.Snapshot); !ok || session != "a b" {
		t.Fatal("session clean", session)
	}
	state.Snapshot["session"] = jsontext.Value(`"   "`)
	if _, ok := sessionField(state.Snapshot); ok {
		t.Fatal("blank session shown")
	}
	state.Snapshot["session"] = jsontext.Value(`"` + strings.Repeat("x", 100) + `"`)
	if session, ok := sessionField(state.Snapshot); !ok || utf8.RuneCountInString(session) != 64 {
		t.Fatal("session cap", len(session))
	}
	if !Unsandboxed(footerState(t, `{"isolation":{"filesystem":false,"backend":"b"}}`)) || Unsandboxed(footerState(t, `{"isolation":{"filesystem":true,"backend":"b"}}`)) || Unsandboxed(footerState(t, `{}`)) {
		t.Fatal("unsandboxed predicate")
	}
}

func TestFooterGitFileReadersAndDirtyScan(t *testing.T) {
	workspace := t.TempDir()
	gitDir := filepath.Join(workspace, ".git")
	if err := os.MkdirAll(filepath.Join(gitDir, "refs", "heads"), 0o700); err != nil {
		t.Fatal(err)
	}
	indexTime := time.Now().Add(-10 * time.Second)
	indexPath := filepath.Join(gitDir, "index")
	if err := os.WriteFile(indexPath, []byte("idx"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chtimes(indexPath, indexTime, indexTime); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(gitDir, "HEAD"), []byte("ref: refs/heads/main\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	// Unborn until a ref exists.
	status := GitStatusUncached(workspace)
	if status == nil || status.Branch != "main" || !status.Unborn || status.Detached {
		t.Fatal("unborn", status)
	}
	if status.Display() != "git main (unborn)" {
		t.Fatal(status.Display())
	}
	if err := os.WriteFile(filepath.Join(gitDir, "refs", "heads", "main"), []byte("0123456789abcdef0123456789abcdef01234567\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "changed.txt"), []byte("new\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	status = GitStatusUncached(workspace)
	if status == nil || status.Branch != "main" || status.Unborn || !status.Dirty || status.Changes != 1 {
		t.Fatal("dirty", status)
	}
	if status.Display() != "git main* +1" {
		t.Fatal(status.Display())
	}
	// Packed refs make the branch born even after the loose ref disappears.
	if err := os.Remove(filepath.Join(gitDir, "refs", "heads", "main")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(gitDir, "packed-refs"), []byte("# pack-refs\n0123456789abcdef0123456789abcdef01234567 refs/heads/main\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if status = GitStatusUncached(workspace); status == nil || status.Unborn {
		t.Fatal("packed ref", status)
	}
	// Detached HEAD uses a lower-case short hash.
	if err := os.WriteFile(filepath.Join(gitDir, "HEAD"), []byte("ABCDEF0123456789abcdef0123456789ABCDEF01\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if status = GitStatusUncached(workspace); status == nil || !status.Detached || status.Branch != "abcdef0" {
		t.Fatal("detached", status)
	}
	// Malformed HEAD, unsafe HEAD ref and symlinked .git fail closed.
	if err := os.WriteFile(filepath.Join(gitDir, "HEAD"), []byte("garbage\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if GitStatusUncached(workspace) != nil {
		t.Fatal("malformed head accepted")
	}
	if err := os.WriteFile(filepath.Join(gitDir, "HEAD"), []byte("ref: refs/../evil\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if GitStatusUncached(workspace) != nil {
		t.Fatal("unsafe ref accepted")
	}
	linkDir := t.TempDir()
	if err := os.MkdirAll(filepath.Join(linkDir, "actual"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(linkDir, "actual", "HEAD"), []byte("ref: refs/heads/main\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(linkDir, "actual"), filepath.Join(linkDir, ".git")); err != nil {
		t.Fatal(err)
	}
	if GitStatusUncached(linkDir) != nil {
		t.Fatal("symlink .git accepted")
	}
	// A .git file points at a separate git directory.
	external := t.TempDir()
	if err := os.MkdirAll(filepath.Join(external, "refs", "heads"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(external, "HEAD"), []byte("ref: refs/heads/work\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(external, "refs", "heads", "work"), []byte("hash\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(external, "index"), []byte("idx"), 0o600); err != nil {
		t.Fatal(err)
	}
	worktree := t.TempDir()
	if err := os.WriteFile(filepath.Join(worktree, ".git"), []byte("gitdir: "+external+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if status = GitStatusUncached(worktree); status == nil || status.Branch != "work" || status.Unborn {
		t.Fatal("gitdir file", status)
	}
	if added, removed, ok := ParseNumstat([]byte("12\t3\ta.go\n-\t-\timg.png\n")); !ok || added != 12 || removed != 3 {
		t.Fatal(added, removed, ok)
	}
	if _, _, ok := ParseNumstat([]byte("12\t3\n")); ok {
		t.Fatal("malformed numstat accepted")
	}
	if paths, ok := nulPaths([]byte("a\x00b\x00")); !ok || len(paths) != 2 || paths[1] != "b" {
		t.Fatal(paths, ok)
	}
	if _, ok := nulPaths([]byte("../evil\x00")); ok {
		t.Fatal("parent path accepted")
	}
	if lines, ok := countFileLines(filepath.Join(workspace, "changed.txt"), 1024); !ok || lines != 1 {
		t.Fatal(lines, ok)
	}
}

func TestFooterGitCommandsCachingAndTimeout(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git is unavailable")
	}
	workspace := t.TempDir()
	git := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = workspace
		if output, err := cmd.CombinedOutput(); err != nil {
			t.Fatal(string(output), err)
		}
	}
	git("init", "-q", "-b", "main")
	git("config", "user.email", "test@example.com")
	git("config", "user.name", "Test")
	if err := os.WriteFile(filepath.Join(workspace, "tracked.txt"), []byte("one\ntwo\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	git("add", "tracked.txt")
	git("commit", "-q", "-m", "initial")
	if err := os.WriteFile(filepath.Join(workspace, "tracked.txt"), []byte("one\ntwo\nthree\nfour\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "untracked.txt"), []byte("new\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	changes := GitChangesUncached(workspace)
	if changes == nil || changes.Added != 3 || changes.Removed != 0 || !changes.Dirty {
		t.Fatal("tracked and untracked", changes)
	}
	now := time.Now()
	first := GitChangesAt(workspace, now)
	if first == nil || *first != *changes {
		t.Fatal("cached initial", first)
	}
	if err := os.WriteFile(filepath.Join(workspace, "untracked.txt"), []byte("new\nmore\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	within := GitChangesAt(workspace, now.Add(gitChangesTTL-1))
	if within == nil || within.Added != 3 {
		t.Fatal("TTL should reuse cached value", within)
	}
	after := GitChangesAt(workspace, now.Add(gitChangesTTL+1))
	if after == nil || after.Added != 4 {
		t.Fatal("stale cache not refreshed", after)
	}
	status := GitStatusUncached(workspace)
	if status == nil || status.Branch != "main" || status.Unborn || !status.Dirty {
		t.Fatal("git status", status)
	}
	// Unborn HEAD counts tracked and untracked files as additions.
	unborn := t.TempDir()
	cmd := exec.Command("git", "init", "-q", "-b", "main")
	cmd.Dir = unborn
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatal(string(output), err)
	}
	if err := os.WriteFile(filepath.Join(unborn, "a.txt"), []byte("one\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	cmd = exec.Command("git", "add", "a.txt")
	cmd.Dir = unborn
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatal(string(output), err)
	}
	if changes = GitChangesUncached(unborn); changes == nil || changes.Added != 1 || changes.Removed != 0 {
		t.Fatal("unborn fallback", changes)
	}
	// Timeout kills a hung git and returns no partial data.
	bin := t.TempDir()
	script := filepath.Join(bin, "git")
	if err := os.WriteFile(script, []byte("#!/bin/sh\nexec /bin/sleep 5\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin)
	start := time.Now()
	if data, ok := runGit(workspace, "status"); ok || data != nil {
		t.Fatal("timeout returned data")
	}
	if elapsed := time.Since(start); elapsed > 4*time.Second {
		t.Fatal("git timeout too slow", elapsed)
	}
}

func TestFooterWorkerAndStyledLocationCounts(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git is unavailable")
	}
	workspace := t.TempDir()
	git := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = workspace
		if output, err := cmd.CombinedOutput(); err != nil {
			t.Fatal(string(output), err)
		}
	}
	git("init", "-q", "-b", "main")
	git("config", "user.email", "test@example.com")
	git("config", "user.name", "Test")
	if err := os.WriteFile(filepath.Join(workspace, "tracked.txt"), []byte("one\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	git("add", "tracked.txt")
	git("commit", "-q", "-m", "initial")
	if err := os.WriteFile(filepath.Join(workspace, "untracked.txt"), []byte("new\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	state := footerState(t, `{"workspace":`+stringQuote(t, workspace)+`,"provider":"p","model":"m"}`)
	if !state.RefreshFooterGit(now) {
		// The first call queues the workspace; poll until the worker answers.
		deadline := time.Now().Add(2 * time.Second)
		for {
			state.RefreshFooterGit(now)
			if _, ok := state.footerGitValue(workspace); ok {
				break
			}
			if time.Now().After(deadline) {
				t.Fatal("footer worker did not finish")
			}
			time.Sleep(2 * time.Millisecond)
		}
	}
	if value, ok := state.footerGitValue(workspace); !ok || value.Status == nil || value.Status.Branch != "main" || value.Changes == nil || value.Changes.Added != 1 {
		t.Fatal("worker value", value, ok)
	}
	if deadline := state.FooterGitDeadline(now); deadline == nil {
		t.Fatal("worker deadline must wake refresh")
	}
	state.Preferences.FooterDetails = true
	for _, width := range []int{30, 120} {
		rows := StyledFooterRows(state, width, now)
		location := rows[0]
		if width == 120 && (!strings.Contains(location.text, "(main*)") || !strings.Contains(location.text, "1+ / 0-")) {
			t.Fatal("location counts missing", width, location.text)
		}
		for i, row := range rows {
			if pieceText(row.pieces) != row.text {
				t.Fatal("piece alignment", width, i, row)
			}
			if DisplayWidth(row.text) > width {
				t.Fatal("wrap", width, row.text)
			}
		}
	}
	// Counts have separate emerald/error tokens and the middle is muted.
	location := StyledFooterRows(state, 120, now)[0]
	foundGreen, foundRed := false, false
	for _, piece := range location.pieces {
		if piece.text == "1+" && piece.token == TokenEmerald {
			foundGreen = true
		}
		if piece.text == "0-" && piece.token == TokenError {
			foundRed = true
		}
	}
	if !foundGreen || !foundRed {
		t.Fatal("count colors", location.pieces)
	}
}

func stringQuote(t *testing.T, value string) string {
	t.Helper()
	data, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}
