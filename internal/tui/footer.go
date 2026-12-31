package tui

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	footerSeparatorText      = " · "
	footerASCIISeparatorText = " | "
	contextCells             = 8
	maxGitTextBytes          = 4096
	maxPackedRefsBytes       = 256 * 1024
	maxScanEntries           = 512
	maxScanDepth             = 8
	maxChanges               = 99
	maxBranchBytes           = 64
	maxSessionChars          = 64
	gitTimeout               = 2 * time.Second
	gitChangesTTL            = 750 * time.Millisecond
	gitIdleInterval          = 60 * time.Second
	maxGitStdout             = 16 * 1024 * 1024
	maxChangeFiles           = 2048
	maxChangeFileBytes       = 4 * 1024 * 1024
	maxChangesCache          = 64
	maxStatusCache           = 32
)

// Segment is one selectable status metric.
type Segment int

const (
	SegmentMode Segment = iota
	SegmentProvider
	SegmentModel
	SegmentQuota
	SegmentCacheHit
	SegmentCtx
	SegmentCache
	SegmentTokens
	SegmentRate
	SegmentCost
)

var allSegments = [...]Segment{SegmentMode, SegmentProvider, SegmentModel, SegmentQuota, SegmentCacheHit, SegmentCtx, SegmentCache, SegmentTokens, SegmentRate, SegmentCost}

func ParseSegment(value string) (Segment, bool) {
	name, ok := protocol.CanonicalStatusSegment(value)
	if !ok {
		return SegmentMode, false
	}
	switch name {
	case "mode":
		return SegmentMode, true
	case "provider":
		return SegmentProvider, true
	case "model":
		return SegmentModel, true
	case "quota":
		return SegmentQuota, true
	case "cache_hit":
		return SegmentCacheHit, true
	case "ctx":
		return SegmentCtx, true
	case "cache":
		return SegmentCache, true
	case "tokens":
		return SegmentTokens, true
	case "rate":
		return SegmentRate, true
	case "cost":
		return SegmentCost, true
	}
	return SegmentMode, false
}

func (s Segment) String() string {
	switch s {
	case SegmentProvider:
		return "provider"
	case SegmentModel:
		return "model"
	case SegmentQuota:
		return "quota"
	case SegmentCacheHit:
		return "cache_hit"
	case SegmentCtx:
		return "ctx"
	case SegmentCache:
		return "cache"
	case SegmentTokens:
		return "tokens"
	case SegmentRate:
		return "rate"
	case SegmentCost:
		return "cost"
	default:
		return "mode"
	}
}

func (s Segment) isLeft() bool {
	return s == SegmentMode || s == SegmentProvider || s == SegmentModel
}

// SanitizeSegments removes duplicates and restores canonical order.
func SanitizeSegments(segments []Segment) []Segment {
	var seen [len(allSegments)]bool
	for _, segment := range segments {
		if segment >= 0 && int(segment) < len(seen) {
			seen[segment] = true
		}
	}
	out := make([]Segment, 0, len(segments))
	for _, segment := range allSegments {
		if seen[segment] {
			out = append(out, segment)
		}
	}
	return out
}

func SanitizeSegmentNames(names []string) []Segment {
	var segments []Segment
	for _, name := range names {
		if segment, ok := ParseSegment(name); ok {
			segments = append(segments, segment)
		}
	}
	return SanitizeSegments(segments)
}

// StatusPreset is a built-in footer density.
type StatusPreset int

const (
	StatusCompact StatusPreset = iota
	StatusFull
	StatusMinimal
	StatusCustom
)

func ParseStatusPreset(value string) (StatusPreset, bool) {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "compact":
		return StatusCompact, true
	case "full":
		return StatusFull, true
	case "minimal":
		return StatusMinimal, true
	case "custom":
		return StatusCustom, true
	}
	return StatusCompact, false
}

func (p StatusPreset) String() string {
	switch p {
	case StatusFull:
		return "full"
	case StatusMinimal:
		return "minimal"
	case StatusCustom:
		return "custom"
	default:
		return "compact"
	}
}

func (p StatusPreset) Segments() []Segment {
	switch p {
	case StatusCompact:
		return append([]Segment(nil), compactSegments[:]...)
	case StatusFull:
		return append([]Segment(nil), allSegments[:]...)
	case StatusMinimal:
		return append([]Segment(nil), minimalSegments[:]...)
	}
	return nil
}

var (
	compactSegments = [...]Segment{SegmentMode, SegmentModel, SegmentQuota, SegmentCacheHit, SegmentCtx, SegmentTokens, SegmentRate, SegmentCost}
	minimalSegments = [...]Segment{SegmentMode, SegmentModel}
)

// ActiveSegments expands a preset; an empty custom list falls back to minimal.
func ActiveSegments(preset StatusPreset, custom []Segment) []Segment {
	if preset == StatusCustom {
		sanitized := SanitizeSegments(custom)
		if len(sanitized) == 0 {
			return append([]Segment(nil), minimalSegments[:]...)
		}
		return sanitized
	}
	return preset.Segments()
}

// Preferences are the local interface selections that affect footer and theme
// rendering. Settings drafts own the full set; zero values are not defaults.
type Preferences struct {
	Colors              bool
	Vim                 bool
	ComposerLineNumbers bool
	Theme               ThemeName
	ToolDetails         bool
	FooterDetails       bool
	StatusPreset        StatusPreset
	StatusSegments      []Segment
}

func DefaultPreferences() Preferences {
	return Preferences{
		Colors:         true,
		Theme:          ThemeDark,
		FooterDetails:  true,
		StatusPreset:   StatusCompact,
		StatusSegments: append([]Segment(nil), compactSegments[:]...),
	}
}

func (p Preferences) ThemeValue() Theme {
	return ThemeFromChoice(p.Colors, p.Theme, ThemeEnvFromEnvironment())
}

// ActiveQuota is the cached quota of the current route account.
type ActiveQuota struct {
	Provider  string
	AccountID string
	Quota     protocol.AccountQuota
	Error     *string
}

func cloneQuotaWindow(window *protocol.QuotaWindow) *protocol.QuotaWindow {
	if window == nil {
		return nil
	}
	copy := *window
	return &copy
}

func cloneAccountQuota(quota protocol.AccountQuota) protocol.AccountQuota {
	return protocol.AccountQuota{
		FiveHour: cloneQuotaWindow(quota.FiveHour),
		Weekly:   cloneQuotaWindow(quota.Weekly),
		Monthly:  cloneQuotaWindow(quota.Monthly),
	}
}

// ActiveQuotaFromAccounts selects the current account windows without
// transferring cached values to a sibling account.
func ActiveQuotaFromAccounts(accounts []protocol.UsageAccount, provider, accountID string) *ActiveQuota {
	if provider == "" {
		return nil
	}
	var chosen *protocol.UsageAccount
	for i := range accounts {
		account := &accounts[i]
		if account.Provider != provider {
			continue
		}
		if accountID != "" {
			if account.AccountID == accountID {
				chosen = account
				break
			}
		} else if chosen == nil && account.Active {
			chosen = account
		}
	}
	if chosen == nil {
		return nil
	}
	hasWindows := chosen.Quota.FiveHour != nil || chosen.Quota.Weekly != nil || chosen.Quota.Monthly != nil
	if !hasWindows && chosen.QuotaError == nil {
		return nil
	}
	var err *string
	if chosen.QuotaError != nil {
		copy := *chosen.QuotaError
		err = &copy
	}
	return &ActiveQuota{Provider: provider, AccountID: chosen.AccountID, Quota: cloneAccountQuota(chosen.Quota), Error: err}
}

func (s *ClientState) ActiveAccount() (string, bool) {
	id, ok := snapshotString(s.Snapshot["account"])
	if !ok || id == "" {
		return "", false
	}
	return id, true
}

// RememberQuota caches usage windows and keeps an omitted window from erasing
// the last known value of the same account.
func (s *ClientState) RememberQuota(accounts []protocol.UsageAccount) {
	next := make([]protocol.UsageAccount, 0, len(accounts))
	for _, original := range accounts {
		account := original
		account.Quota = cloneAccountQuota(original.Quota)
		for _, known := range s.UsageAccounts {
			if known.Provider == account.Provider && known.AccountID == account.AccountID {
				if account.Quota.FiveHour == nil {
					account.Quota.FiveHour = cloneQuotaWindow(known.Quota.FiveHour)
				}
				if account.Quota.Weekly == nil {
					account.Quota.Weekly = cloneQuotaWindow(known.Quota.Weekly)
				}
				if account.Quota.Monthly == nil {
					account.Quota.Monthly = cloneQuotaWindow(known.Quota.Monthly)
				}
				break
			}
		}
		next = append(next, account)
	}
	s.UsageAccounts = next
	s.SelectQuota()
}

// SelectQuota points the footer at the cached account of the current route.
func (s *ClientState) SelectQuota() {
	if len(s.UsageAccounts) == 0 {
		return
	}
	provider, _ := snapshotString(s.Snapshot["provider"])
	active, _ := s.ActiveAccount()
	s.Quota = ActiveQuotaFromAccounts(s.UsageAccounts, provider, active)
}

func footerSeparator(ascii bool) string {
	if ascii {
		return footerASCIISeparatorText
	}
	return footerSeparatorText
}

func footerClean(text string) string {
	return strings.Join(strings.Fields(Sanitize(text)), " ")
}

func footerFit(text string, width int) string {
	text = footerClean(text)
	if DisplayWidth(text) <= width {
		return text
	}
	if width < 3 {
		return strings.Repeat(".", max(0, width))
	}
	budget := width - 3
	var result strings.Builder
	used := 0
	g := newGraphemes(text)
	for g.Next() {
		cluster := g.Str()
		clusterWidth := g.Width()
		if used+clusterWidth > budget {
			break
		}
		used += clusterWidth
		result.WriteString(cluster)
	}
	trimmed := strings.TrimRight(result.String(), " ")
	return trimmed + "..."
}

func footerCompact(value uint64) string { return protocol.CompactTokens(value) }

func footerPercent(value float64) string {
	if value > 0 && value < 1 {
		return "<1%"
	}
	return strconv.FormatFloat(value, 'f', 0, 64) + "%"
}

func snapshotString(raw jsontext.Value) (string, bool) {
	if len(raw) == 0 || raw.Kind() != '"' {
		return "", false
	}
	var value string
	if json.Unmarshal(raw, &value) != nil {
		return "", false
	}
	return value, true
}
func snapshotBool(raw jsontext.Value) (bool, bool) {
	if len(raw) == 0 || raw.Kind() != 't' && raw.Kind() != 'f' {
		return false, false
	}
	var value bool
	if json.Unmarshal(raw, &value) != nil {
		return false, false
	}
	return value, true
}
func snapshotFloat(raw jsontext.Value) (float64, bool) {
	if len(raw) == 0 || raw.Kind() != '0' {
		return 0, false
	}
	var value float64
	if json.Unmarshal(raw, &value) != nil {
		return 0, false
	}
	return value, true
}
func snapshotUintValue(raw jsontext.Value) (uint64, bool) {
	if len(raw) == 0 || raw.Kind() != '0' {
		return 0, false
	}
	var value uint64
	if json.Unmarshal(raw, &value) != nil {
		return 0, false
	}
	return value, true
}
func snapshotArray(raw jsontext.Value) ([]jsontext.Value, bool) {
	if len(raw) == 0 || raw.Kind() != '[' {
		return nil, false
	}
	var values []jsontext.Value
	if json.Unmarshal(raw, &values) != nil {
		return nil, false
	}
	return values, true
}
func snapshotObject(raw jsontext.Value) (map[string]jsontext.Value, bool) {
	if len(raw) == 0 || raw.Kind() != '{' {
		return nil, false
	}
	var values map[string]jsontext.Value
	if json.Unmarshal(raw, &values) != nil || values == nil {
		return nil, false
	}
	return values, true
}

func contextUsed(state *ClientState, snapshot map[string]jsontext.Value) (uint64, bool) {
	if state.ContextTokens > 0 {
		return state.ContextTokens, true
	}
	return snapshotUintValue(snapshot["context_used"])
}

func contextPercent(state *ClientState, snapshot map[string]jsontext.Value) (float64, bool) {
	limit, _ := snapshotUintValue(snapshot["context_limit"])
	if limit > 0 {
		if used, ok := contextUsed(state, snapshot); ok {
			return float64(used) * 100 / float64(limit), true
		}
	}
	value, ok := snapshotFloat(snapshot["context_percent"])
	if ok && value >= 0 {
		return value, true
	}
	return 0, false
}

// ContextBar fills at least one cell for positive usage.
func contextBar(value float64, cells int) string {
	if cells < 1 {
		cells = 1
	}
	ratio := value / 100
	if math.IsNaN(ratio) {
		ratio = 0
	} else {
		ratio = min(1, max(0, ratio))
	}
	filled := 0
	if ratio > 0 {
		filled = min(cells, max(1, int(ceilFloat(ratio*float64(cells)))))
	}
	return "[" + strings.Repeat("█", filled) + strings.Repeat("░", cells-filled) + "]"
}

func ceilFloat(v float64) float64 {
	i := float64(int64(v))
	if v > i {
		return i + 1
	}
	return i
}

func contextFields(state *ClientState, snapshot map[string]jsontext.Value) []string {
	value, ok := contextPercent(state, snapshot)
	if !ok {
		return nil
	}
	used, hasUsed := contextUsed(state, snapshot)
	limit, _ := snapshotUintValue(snapshot["context_limit"])
	compactLimit, _ := snapshotUintValue(snapshot["compact_limit"])
	compactHint := ""
	if compactLimit > 0 {
		compactHint = " (" + footerCompact(compactLimit) + ")"
	}
	estimated, _ := snapshotBool(snapshot["context_estimated"])
	prefix := "ctx "
	if estimated {
		prefix = "ctx ~"
	}
	var fields []string
	if hasUsed && limit > 0 {
		fields = append(fields, prefix+footerCompact(used)+"/"+footerCompact(limit)+compactHint+" "+contextBar(value, contextCells)+" "+footerPercent(value))
		fields = append(fields, prefix+footerCompact(used)+"/"+footerCompact(limit)+compactHint+" "+footerPercent(value))
	}
	fields = append(fields, prefix+footerPercent(value))
	return fields
}

func costField(snapshot map[string]jsontext.Value) (string, bool) {
	cost, ok := snapshotFloat(snapshot["cost_usd"])
	if !ok || cost < 0 {
		return "", false
	}
	if cost > 0 && cost < 0.01 {
		return "<$0.01", true
	}
	return "$" + strconv.FormatFloat(cost, 'f', 2, 64), true
}

// CacheField renders read/write counters only when nonzero.
func cacheField(state *ClientState) (string, bool) {
	if state.CacheReadTokens == 0 && state.CacheWriteTokens == 0 {
		return "", false
	}
	var field string
	if state.CacheReadTokens != 0 {
		field += "R" + footerCompact(state.CacheReadTokens)
	}
	if state.CacheWriteTokens != 0 {
		if field != "" {
			field += " "
		}
		field += "W" + footerCompact(state.CacheWriteTokens)
	}
	return field, true
}

// CacheHitPercent returns the whole-percent hit rate, clamped to 0-100.
func CacheHitPercent(read, write, input uint64) (uint64, bool) {
	if read == 0 && write == 0 {
		return 0, false
	}
	total := saturatingAdd(saturatingAdd(input, read), write)
	if total == 0 {
		return 0, false
	}
	percent := uint64(roundFloat(float64(read) * 100 / float64(total)))
	return min(percent, 100), true
}

func routeCacheHit(state *ClientState) (uint64, bool) {
	read := saturatingSub(state.CacheReadTokens, state.CacheBase[0])
	write := saturatingSub(state.CacheWriteTokens, state.CacheBase[1])
	input := saturatingSub(state.InputTokens, state.CacheBase[2])
	return CacheHitPercent(read, write, input)
}
func saturatingSub(a, b uint64) uint64 {
	if b >= a {
		return 0
	}
	return a - b
}
func roundFloat(v float64) float64 {
	whole := float64(int64(v))
	if v >= 0 && v-whole >= 0.5 {
		return whole + 1
	}
	if v < 0 && whole-v >= 0.5 {
		return whole - 1
	}
	return whole
}

func cacheHitField(state *ClientState) (string, bool) {
	if percent, ok := routeCacheHit(state); ok {
		return "CH " + strconv.FormatUint(percent, 10) + "%", true
	}
	if state.CacheReset {
		return "CH -%", true
	}
	return "", false
}

// CacheHitToken colors red up to 70%, warning to 90%, emerald above.
func CacheHitToken(percent *uint64) Token {
	if percent == nil {
		return TokenMuted
	}
	if *percent <= 70 {
		return TokenError
	}
	if *percent <= 90 {
		return TokenWarning
	}
	return TokenEmerald
}

func tokensField(state *ClientState) (string, bool) {
	if state.InputTokens == 0 && state.OutputTokens == 0 {
		return "", false
	}
	cached := saturatingAdd(state.CacheReadTokens, state.CacheWriteTokens)
	return "↑" + footerCompact(state.InputTokens) + "/" + footerCompact(cached) + " ↓" + footerCompact(state.OutputTokens), true
}

func rateField(state *ClientState, now time.Time) (string, bool) {
	if !state.Activity.Started() {
		return "", false
	}
	elapsed := state.Activity.Elapsed(now).Seconds()
	if elapsed <= 0 {
		return "", false
	}
	reported := saturatingSub(state.OutputTokens, state.InteractionOutputStart)
	estimated := uint64(0)
	if reported == 0 {
		total := 0
		for _, entry := range state.View.Entries {
			if entry.Turn == nil {
				continue
			}
			total += len(state.View.EntryText(entry))
		}
		estimated = uint64(total+3) / 4
	}
	if reported == 0 {
		reported = estimated
	}
	if reported == 0 {
		return "", false
	}
	return strconv.FormatFloat(float64(reported)/elapsed, 'f', 1, 64) + " t/s", true
}

func liveQuotaField(state *ClientState, ascii bool) (string, bool) {
	live := state.Quota
	if live == nil {
		return "", false
	}
	provider, _ := snapshotString(state.Snapshot["provider"])
	if live.Provider != provider {
		return "", false
	}
	if active, ok := state.ActiveAccount(); ok && active != live.AccountID {
		return "", false
	}
	separator := footerSeparator(ascii)
	var parts []string
	if live.Quota.FiveHour != nil {
		parts = append(parts, "5h "+strconv.Itoa(int(live.Quota.FiveHour.RemainingPercent))+"%")
	}
	if live.Quota.Weekly != nil {
		parts = append(parts, "7d "+strconv.Itoa(int(live.Quota.Weekly.RemainingPercent))+"%")
	}
	if len(parts) == 0 {
		if live.Error != nil {
			return "quota unavailable: " + footerClean(*live.Error), true
		}
		return "", false
	}
	return strings.Join(parts, separator), true
}

// QuotaToken colors urgent low quotas red at 5% and warning to 20%.
func QuotaToken(percent *uint8) Token {
	if percent == nil {
		return TokenMuted
	}
	if *percent <= 5 {
		return TokenError
	}
	if *percent <= 20 {
		return TokenWarning
	}
	return TokenEmerald
}

func snapshotQuotaPercent(snapshot map[string]jsontext.Value) (uint8, bool) {
	quota, ok := snapshotObject(snapshot["quota"])
	if !ok {
		return 0, false
	}
	value, ok := snapshotFloat(quota["remaining_percent"])
	if !ok || value < 0 || value > 100 {
		return 0, false
	}
	return uint8(roundFloat(value)), true
}

func snapshotQuotaField(snapshot map[string]jsontext.Value) (string, bool) {
	percent, ok := snapshotQuotaPercent(snapshot)
	if !ok {
		return "", false
	}
	return "quota " + strconv.Itoa(int(percent)) + "%", true
}

func quotaField(state *ClientState, ascii bool) (string, bool) {
	if live, ok := liveQuotaField(state, ascii); ok {
		return live, true
	}
	return snapshotQuotaField(state.Snapshot)
}

func quotaColor(state *ClientState) Token {
	if live := state.Quota; live != nil {
		provider, _ := snapshotString(state.Snapshot["provider"])
		active, hasActive := state.ActiveAccount()
		if live.Provider == provider && (!hasActive || active == live.AccountID) {
			var lowest uint8
			hasLowest := false
			for _, window := range []*protocol.QuotaWindow{live.Quota.FiveHour, live.Quota.Weekly} {
				if window != nil && (!hasLowest || window.RemainingPercent < lowest) {
					lowest, hasLowest = window.RemainingPercent, true
				}
			}
			if hasLowest {
				return QuotaToken(&lowest)
			}
		}
	}
	if percent, ok := snapshotQuotaPercent(state.Snapshot); ok {
		return QuotaToken(&percent)
	}
	return QuotaToken(nil)
}

func quotaGrouped(segments []Segment, quota string, hasQuota bool) bool {
	if !hasQuota {
		return false
	}
	for _, segment := range segments {
		if segment == SegmentModel {
			for _, other := range segments {
				if other == SegmentQuota {
					return true
				}
			}
		}
	}
	return false
}

func footerWorkspace(snapshot map[string]jsontext.Value) (string, bool) {
	raw, ok := snapshotString(snapshot["workspace"])
	if !ok {
		return "", false
	}
	raw = footerClean(raw)
	if raw == "" {
		return "", false
	}
	if home := footerClean(os.Getenv("HOME")); home != "" {
		home = strings.TrimRight(home, "/")
		if home != "" {
			if raw == home {
				return "~", true
			}
			if strings.HasPrefix(raw, home) {
				rest := strings.TrimPrefix(raw, home)
				if strings.HasPrefix(rest, "/") || strings.HasPrefix(rest, "\\") {
					return "~" + rest, true
				}
			}
		}
	}
	return raw, true
}

func footerModeField(snapshot map[string]jsontext.Value) string {
	raw, _ := snapshotString(snapshot["mode"])
	mode := strings.ToUpper(footerClean(raw))
	if mode == "" {
		return "PLAN"
	}
	return mode
}

type routeRole int

const (
	rolePrimary routeRole = iota + 1
	roleSecondary
	roleTertiary
	roleQuaternary
	roleQuinary
	roleSenary
	roleSeptenary
	roleFallback
)

func parseRouteRole(value string) (routeRole, bool) {
	switch value {
	case "primary":
		return rolePrimary, true
	case "secondary":
		return roleSecondary, true
	case "tertiary":
		return roleTertiary, true
	case "quaternary":
		return roleQuaternary, true
	case "quinary":
		return roleQuinary, true
	case "senary":
		return roleSenary, true
	case "septenary":
		return roleSeptenary, true
	case "fallback":
		return roleFallback, true
	}
	return 0, false
}

func (r routeRole) badge(ascii bool) string {
	if ascii {
		switch r {
		case rolePrimary:
			return "[P] primary"
		case roleSecondary:
			return "[S] secondary"
		case roleTertiary:
			return "[T] tertiary"
		case roleQuaternary:
			return "[Q] quaternary"
		case roleQuinary:
			return "[5] quinary"
		case roleSenary:
			return "[6] senary"
		case roleSeptenary:
			return "[7] septenary"
		case roleFallback:
			return "[F] fallback"
		}
	}
	switch r {
	case rolePrimary:
		return "🧠 primary"
	case roleSecondary:
		return "⚡ secondary"
	case roleTertiary:
		return "⚡ tertiary"
	case roleQuaternary:
		return "⚡ quaternary"
	case roleQuinary:
		return "⚡ quinary"
	case roleSenary:
		return "⚡ senary"
	case roleSeptenary:
		return "⚡ septenary"
	case roleFallback:
		return "⚡ fallback"
	}
	return ""
}

func (r routeRole) token() Token {
	if r == rolePrimary {
		return TokenEmerald
	}
	return TokenWarning
}

func footerRouteRole(snapshot map[string]jsontext.Value) (routeRole, bool) {
	value, ok := snapshotString(snapshot["route_role"])
	if !ok {
		return 0, false
	}
	return parseRouteRole(value)
}

func providerModelField(snapshot map[string]jsontext.Value, segments []Segment) (string, bool) {
	hasProvider, hasModel := false, false
	for _, segment := range segments {
		if segment == SegmentProvider {
			hasProvider = true
		}
		if segment == SegmentModel {
			hasModel = true
		}
	}
	if !hasProvider && !hasModel {
		return "", false
	}
	providerName, okProvider := snapshotString(snapshot["provider"])
	if okProvider {
		providerName = footerClean(providerName)
		okProvider = providerName != ""
	}
	modelName, okModel := snapshotString(snapshot["model"])
	if okModel {
		modelName = footerClean(modelName)
		okModel = modelName != ""
	}
	if !okProvider && !okModel {
		return "no model selected", true
	}
	if !okProvider {
		providerName = "no provider"
	}
	if hasModel {
		if !okModel {
			modelName = "no model"
		}
		return providerName + "/" + modelName, true
	}
	return providerName, true
}

func statusLeftParts(state *ClientState, segments []Segment, ascii bool, quota string, hasQuota bool) []Piece {
	var parts []Piece
	if identity, ok := providerModelField(state.Snapshot, segments); ok {
		separator := footerSeparator(ascii)
		if len(parts) > 0 {
			parts = append(parts, Piece{text: separator, token: TokenMuted})
		}
		if role, ok := footerRouteRole(state.Snapshot); ok {
			parts = append(parts, Piece{text: role.badge(ascii), token: role.token()}, Piece{text: separator, token: TokenMuted})
		}
		parts = append(parts, Piece{text: identity, token: TokenMuted})
		hasModel := false
		for _, segment := range segments {
			if segment == SegmentModel {
				hasModel = true
			}
		}
		if hasModel {
			level, hasLevel := snapshotString(state.Snapshot["reasoning_effort"])
			// A running turn keeps its level, so only an idle client shows the request.
			if !state.Busy {
				level, hasLevel = state.thinkingLevel()
				hasLevel = hasLevel && level != ""
			}
			if !hasLevel {
				if levels, ok := snapshotArray(state.Snapshot["reasoning_efforts"]); ok && len(levels) > 0 {
					level, hasLevel = "default", true
				}
			}
			if hasLevel {
				parts = append(parts, Piece{text: " ", token: TokenMuted}, Piece{text: level, token: TokenEmerald})
			}
		}
		if quotaGrouped(segments, quota, hasQuota) {
			parts = append(parts, Piece{text: separator, token: TokenMuted}, Piece{text: quota, token: quotaColor(state)})
		}
	}
	return parts
}

func statusRight(state *ClientState, snapshot map[string]jsontext.Value, now time.Time, segments []Segment, budget int, ascii bool, quota string, hasQuota bool) string {
	if budget <= 0 {
		return ""
	}
	separator := footerSeparator(ascii)
	row := ""
	used := 0
	for _, segment := range segments {
		if segment.isLeft() {
			continue
		}
		var candidates []string
		switch segment {
		case SegmentQuota:
			if quotaGrouped(segments, quota, hasQuota) {
				continue
			}
			if hasQuota {
				candidates = []string{quota}
			}
		case SegmentCacheHit:
			if field, ok := cacheHitField(state); ok {
				candidates = []string{field}
			}
		case SegmentCtx:
			candidates = contextFields(state, snapshot)
		case SegmentCache:
			if field, ok := cacheField(state); ok {
				candidates = []string{field}
			}
		case SegmentCost:
			if field, ok := costField(snapshot); ok {
				candidates = []string{field}
			}
		case SegmentTokens:
			if field, ok := tokensField(state); ok {
				candidates = []string{field}
			}
		case SegmentRate:
			if field, ok := rateField(state, now); ok {
				candidates = []string{field}
			}
		}
		separatorWidth := 0
		if row != "" {
			separatorWidth = DisplayWidth(separator)
		}
		chosen := ""
		for _, field := range candidates {
			if used+separatorWidth+DisplayWidth(field) <= budget {
				chosen = field
				break
			}
		}
		if chosen == "" {
			continue
		}
		if row != "" {
			row += separator
		}
		row += chosen
		used += separatorWidth + DisplayWidth(chosen)
	}
	return row
}

func composeFooterRow(left, right string, width int) string {
	if right == "" {
		return footerFit(left, width)
	}
	if left == "" {
		return footerFit(right, width)
	}
	left = footerFit(left, width)
	if DisplayWidth(left)+1+DisplayWidth(right) > width {
		return left
	}
	gap := width - DisplayWidth(left) - DisplayWidth(right)
	return left + strings.Repeat(" ", max(0, gap)) + right
}

// Unsandboxed reports whether the snapshot advertises a backend without
// filesystem isolation.
func Unsandboxed(state *ClientState) bool {
	isolation, ok := snapshotObject(state.Snapshot["isolation"])
	if !ok {
		return false
	}
	filesystem, _ := snapshotBool(isolation["filesystem"])
	_, hasBackend := snapshotString(isolation["backend"])
	return !filesystem && hasBackend
}

// Piece is one styled text fragment.
type Piece struct {
	text  string
	token Token
}

func (p Piece) Text() string { return p.text }
func (p Piece) Token() Token { return p.token }

type locationParts struct {
	unsandboxed  bool
	workspace    string
	hasWorkspace bool
	branch       string
	hasBranch    bool
	changes      *GitChanges
}

func gatherLocationParts(state *ClientState, now time.Time) locationParts {
	workspaceRaw, _ := snapshotString(state.Snapshot["workspace"])
	state.RefreshFooterGit(now)
	var cached *gitSnapshot
	if workspaceRaw != "" {
		if value, ok := state.footerGitValue(workspaceRaw); ok {
			cached = &value
		}
	}
	var status *GitStatus
	var changes *GitChanges
	if cached != nil {
		status = cached.Status
		if cached.Changes != nil {
			changeCopy := *cached.Changes
			changes = &changeCopy
		}
	}
	dirty := status != nil && status.Dirty || changes != nil && changes.Dirty
	parts := locationParts{unsandboxed: Unsandboxed(state), changes: changes}
	parts.workspace, parts.hasWorkspace = footerWorkspace(state.Snapshot)
	if status != nil {
		suffix := ""
		if dirty {
			suffix = "*"
		}
		parts.branch = "(" + status.Branch + suffix + ")"
		parts.hasBranch = true
	}
	return parts
}

func (p locationParts) left() string {
	var pieces []string
	if p.unsandboxed {
		pieces = append(pieces, "UNSANDBOXED")
	}
	if p.hasWorkspace {
		pieces = append(pieces, p.workspace)
	}
	if p.hasBranch {
		pieces = append(pieces, p.branch)
	}
	return strings.Join(pieces, " ")
}

func (p locationParts) counts() (string, bool) {
	if p.changes == nil || p.changes.Added == 0 && p.changes.Removed == 0 {
		return "", false
	}
	return strconv.FormatUint(p.changes.Added, 10) + "+ / " + strconv.FormatUint(p.changes.Removed, 10) + "-", true
}

func metricRenderWithPreferences(state *ClientState, preferences Preferences, width int, now time.Time, ascii bool) renderedRow {
	segments := ActiveSegments(preferences.StatusPreset, preferences.StatusSegments)
	quota, hasQuota := quotaField(state, ascii)
	leftParts := statusLeftParts(state, segments, ascii, quota, hasQuota)
	left := pieceText(leftParts)
	leftFit := footerFit(left, width)
	budget := max(0, width-DisplayWidth(leftFit)-1)
	right := statusRight(state, state.Snapshot, now, segments, budget, ascii, quota, hasQuota)
	if right == "" {
		if leftFit == left {
			return renderedRow{text: leftFit, pieces: leftParts}
		}
		return plainRenderedRow(leftFit, TokenMuted)
	}
	if leftFit == "" {
		return renderedRow{text: right, pieces: rightPieces(state, right, ascii)}
	}
	if DisplayWidth(leftFit)+1+DisplayWidth(right) > width {
		return plainRenderedRow(leftFit, TokenMuted)
	}
	gap := width - DisplayWidth(leftFit) - DisplayWidth(right)
	text := leftFit + strings.Repeat(" ", max(0, gap)) + right
	var pieces []Piece
	if leftFit == left {
		pieces = append(pieces, leftParts...)
	} else {
		pieces = append(pieces, Piece{text: leftFit, token: TokenMuted})
	}
	if gap > 0 {
		pieces = append(pieces, Piece{text: strings.Repeat(" ", gap), token: TokenMuted})
	}
	pieces = append(pieces, rightPieces(state, right, ascii)...)
	return renderedRow{text: text, pieces: pieces}
}

func metricRow(state *ClientState, width int, now time.Time, ascii bool) string {
	return metricRenderWithPreferences(state, state.Preferences, width, now, ascii).text
}

func locationRow(state *ClientState, width int, now time.Time) string {
	parts := gatherLocationParts(state, now)
	counts, _ := parts.counts()
	return composeFooterRow(parts.left(), counts, width)
}

func statusIncludesMode() bool { return true }

func readOnlyHost(snapshot map[string]jsontext.Value) bool {
	value, _ := snapshotBool(snapshot["read_only_host"])
	return value
}

func sessionField(snapshot map[string]jsontext.Value) (string, bool) {
	id, ok := snapshotString(snapshot["session"])
	if !ok {
		return "", false
	}
	id = footerClean(id)
	runes := []rune(id)
	if len(runes) > maxSessionChars {
		id = string(runes[:maxSessionChars])
	}
	id = strings.TrimRight(id, " ")
	return id, id != ""
}

func modeBadge(snapshot map[string]jsontext.Value, ascii bool) Piece {
	yolo, _ := snapshotBool(snapshot["yolo"])
	if yolo {
		label := "🔥 YOLO"
		if ascii {
			label = "[YOLO]"
		}
		return Piece{text: label, token: TokenError}
	}
	if readOnlyHost(snapshot) {
		label := "🔒 READ-ONLY"
		if ascii {
			label = "[READ-ONLY]"
		}
		return Piece{text: label, token: TokenWarning}
	}
	mode := footerModeField(snapshot)
	label := "❓ " + mode
	token := TokenWarning
	if ascii {
		label = "[" + mode + "]"
	} else if mode == "EXEC" {
		label = "🔧 " + mode
	}
	if mode == "EXEC" {
		token = TokenEmerald
	}
	return Piece{text: label, token: token}
}

func policyBadge(snapshot map[string]jsontext.Value, ascii bool) (Piece, bool) {
	policy, ok := snapshotString(snapshot["approval_policy"])
	if !ok {
		return Piece{}, false
	}
	switch policy {
	case "off":
		if ascii {
			return Piece{text: "[approval off]", token: TokenWarning}, true
		}
		return Piece{text: "🔓 approval off", token: TokenWarning}, true
	case "lax":
		if ascii {
			return Piece{text: "[approval lax]", token: TokenEmerald}, true
		}
		return Piece{text: "🛡 approval lax", token: TokenEmerald}, true
	case "strict":
		if ascii {
			return Piece{text: "[approval strict]", token: TokenCyan}, true
		}
		return Piece{text: "🛡 approval strict", token: TokenCyan}, true
	}
	return Piece{}, false
}

func subAgentUsage(snapshot map[string]jsontext.Value) (string, bool) {
	delegation, ok := snapshotObject(snapshot["delegation"])
	if !ok {
		return "", false
	}
	maximum, ok := snapshotUintValue(delegation["max_subagents"])
	if !ok {
		return "", false
	}
	running := uint64(0)
	if agents, ok := snapshotArray(delegation["agents"]); ok {
		for _, rawAgent := range agents {
			agent, ok := snapshotObject(rawAgent)
			if !ok {
				continue
			}
			status, _ := snapshotString(agent["status"])
			if status == "running" {
				running++
			}
		}
	}
	return strconv.FormatUint(running, 10) + "/" + strconv.FormatUint(maximum, 10), true
}

func subAgentBadge(snapshot map[string]jsontext.Value, ascii bool) Piece {
	delegation, ok := snapshotObject(snapshot["delegation"])
	enabled := false
	if ok {
		enabled, _ = snapshotBool(delegation["enabled"])
	}
	if !enabled {
		label := "🤖 Sub-agents: OFF"
		if ascii {
			label = "[SUB OFF]"
		}
		return Piece{text: label, token: TokenMuted}
	}
	usage, hasUsage := subAgentUsage(snapshot)
	if ascii {
		if hasUsage {
			return Piece{text: "[SUB ON " + usage + "]", token: TokenEmerald}
		}
		return Piece{text: "[SUB ON]", token: TokenEmerald}
	}
	if hasUsage {
		return Piece{text: "🤖 Sub-agents: ON (" + usage + ")", token: TokenEmerald}
	}
	return Piece{text: "🤖 Sub-agents: ON", token: TokenEmerald}
}

func jobsBadge(state *ClientState, ascii bool) Piece {
	running := min(uint64(max(0, state.RunningJobs)), uint64(protocol.MaxRunningJobs))
	if ascii {
		return Piece{text: "[JOBS " + strconv.FormatUint(running, 10) + "/" + strconv.Itoa(protocol.MaxRunningJobs) + "]", token: TokenCyan}
	}
	return Piece{text: "💼 Jobs (" + strconv.FormatUint(running, 10) + "/" + strconv.Itoa(protocol.MaxRunningJobs) + ")", token: TokenCyan}
}

func servicesBadge(state *ClientState, ascii bool, now time.Time, glyph bool) Piece {
	running := min(uint64(max(0, state.RunningServices)), uint64(protocol.MaxRunningServices))
	if ascii {
		return Piece{text: "[SERVICES " + strconv.FormatUint(running, 10) + "/" + strconv.Itoa(protocol.MaxRunningServices) + "]", token: TokenCyan}
	}
	suffix := "Services (" + strconv.FormatUint(running, 10) + "/" + strconv.Itoa(protocol.MaxRunningServices) + ")"
	if !glyph {
		return Piece{text: suffix, token: TokenCyan}
	}
	mark := SpinnerGlyph(now, false)
	if state.RunningServices == 0 {
		mark = SpinnerStopped
	}
	return Piece{text: mark + " " + suffix, token: TokenCyan}
}

func statusBadges(state *ClientState, ascii bool, now time.Time, glyph bool) []Piece {
	var badges []Piece
	if statusIncludesMode() {
		badges = append(badges, modeBadge(state.Snapshot, ascii))
	}
	if badge, ok := policyBadge(state.Snapshot, ascii); ok {
		badges = append(badges, badge)
	}
	if adhd, _ := snapshotBool(state.Snapshot["adhd"]); adhd {
		label := "⚡ ADHD ON"
		if ascii {
			label = "[ADHD ON]"
		}
		badges = append(badges, Piece{text: label, token: TokenWarning})
	}
	badges = append(badges, subAgentBadge(state.Snapshot, ascii))
	badges = append(badges, jobsBadge(state, ascii))
	badges = append(badges, servicesBadge(state, ascii, now, glyph))
	if session, ok := sessionField(state.Snapshot); ok {
		label := "session " + session
		if ascii {
			label = "[session " + session + "]"
		}
		badges = append(badges, Piece{text: label, token: TokenMuted})
	}
	return badges
}

func statusRender(state *ClientState, width int, ascii bool, now time.Time) renderedRow {
	ascii = ascii || width < 40
	separator := footerSeparator(ascii)
	badges := statusBadges(state, ascii, now, true)
	if !ascii && DisplayWidth(joinedPieceText(badges, separator)) > width {
		badges = statusBadges(state, ascii, now, false)
	}
	for {
		text := joinedPieceText(badges, separator)
		if DisplayWidth(text) <= width {
			return renderedRow{text: text, pieces: joinedPieces(badges, separator)}
		}
		if len(badges) == 0 {
			return plainRenderedRow("", TokenMuted)
		}
		badges = badges[:len(badges)-1]
	}
}

func joinedPieceText(pieces []Piece, separator string) string {
	texts := make([]string, len(pieces))
	for i, piece := range pieces {
		texts[i] = piece.text
	}
	return strings.Join(texts, separator)
}

func joinedPieces(pieces []Piece, separator string) []Piece {
	out := make([]Piece, 0, len(pieces)*2)
	for i, piece := range pieces {
		if i > 0 {
			out = append(out, Piece{text: separator, token: TokenMuted})
		}
		out = append(out, piece)
	}
	return out
}

func pieceText(pieces []Piece) string {
	var text strings.Builder
	for _, piece := range pieces {
		text.WriteString(piece.text)
	}
	return text.String()
}

func rightPieces(state *ClientState, right string, ascii bool) []Piece {
	type span struct {
		start, end int
		token      Token
	}
	var spans []span
	if field, ok := cacheHitField(state); ok {
		if start := strings.Index(right, field); start >= 0 {
			percent, hitOk := routeCacheHit(state)
			var pointer *uint64
			if hitOk {
				p := percent
				pointer = &p
			}
			spans = append(spans, span{start, start + len(field), CacheHitToken(pointer)})
		}
	}
	if field, ok := quotaField(state, ascii); ok {
		if start := strings.Index(right, field); start >= 0 {
			spans = append(spans, span{start, start + len(field), quotaColor(state)})
		}
	}
	// Rust sorts by start and skips overlapping spans; stable insertion order.
	for i := 1; i < len(spans); i++ {
		for j := i; j > 0 && spans[j].start < spans[j-1].start; j-- {
			spans[j], spans[j-1] = spans[j-1], spans[j]
		}
	}
	var pieces []Piece
	cursor := 0
	for _, s := range spans {
		if s.start < cursor || s.start > s.end || s.end > len(right) {
			continue
		}
		if s.start > cursor {
			pieces = append(pieces, Piece{text: right[cursor:s.start], token: TokenMuted})
		}
		pieces = append(pieces, Piece{text: right[s.start:s.end], token: s.token})
		cursor = s.end
	}
	if cursor < len(right) {
		pieces = append(pieces, Piece{text: right[cursor:], token: TokenMuted})
	}
	return pieces
}

// FooterDataRows is the number of data rows excluding the adaptive hint.
func FooterDataRows(state *ClientState) int {
	extra := 0
	if state.Preferences.FooterDetails {
		extra = 1
	}
	return 2 + extra
}

func FooterDataRowsAt(state *ClientState, terminalHeight int) int {
	if terminalHeight < 24 {
		extra := 0
		if state.Preferences.FooterDetails {
			extra = 1
		}
		return 1 + extra
	}
	return FooterDataRows(state)
}

func footerRowsWithAscii(state *ClientState, width int, now time.Time, ascii bool) []string {
	out := []string{locationRow(state, width, now)}
	if state.Preferences.FooterDetails {
		out = append(out, metricRow(state, width, now, ascii))
	}
	out = append(out, statusRender(state, width, ascii, now).text)
	return out
}

// FooterRows returns plain rows for the current theme.
func FooterRows(state *ClientState, width int, now time.Time) []string {
	return footerRowsWithAscii(state, width, now, CurrentTheme(state.Preferences.Colors).ASCII)
}

// FooterRowsASCII is portable rendering for tests and ASCII terminals.
func FooterRowsASCII(state *ClientState, width int, now time.Time) []string {
	return footerRowsWithAscii(state, width, now, true)
}

type renderedRow struct {
	text   string
	pieces []Piece
}

func plainRenderedRow(text string, token Token) renderedRow {
	row := renderedRow{text: text}
	if text != "" {
		row.pieces = []Piece{{text: text, token: token}}
	}
	return row
}

func locationSpans(parts locationParts, theme Theme) []Piece {
	var spans []Piece
	if parts.unsandboxed {
		spans = append(spans, Piece{text: "UNSANDBOXED ", token: TokenWarning})
	}
	if parts.hasWorkspace {
		spans = append(spans, Piece{text: parts.workspace, token: TokenMuted})
	}
	if parts.hasBranch {
		if len(spans) > 0 && !strings.HasSuffix(pieceText(spans), " ") {
			spans = append(spans, Piece{text: " ", token: TokenMuted})
		}
		spans = append(spans, Piece{text: parts.branch, token: TokenMuted})
	}
	return spans
}

func countSpans(changes GitChanges) []Piece {
	return []Piece{
		{text: strconv.FormatUint(changes.Added, 10) + "+", token: TokenEmerald},
		{text: " / ", token: TokenMuted},
		{text: strconv.FormatUint(changes.Removed, 10) + "-", token: TokenError},
	}
}

func styledLocationRow(state *ClientState, width int, now time.Time, theme Theme) renderedRow {
	parts := gatherLocationParts(state, now)
	left := parts.left()
	leftFit := footerFit(left, width)
	counts, hasCounts := parts.counts()
	if hasCounts && leftFit == left && leftFit != "" && DisplayWidth(leftFit)+1+DisplayWidth(counts) <= width {
		spans := locationSpans(parts, theme)
		gap := width - DisplayWidth(leftFit) - DisplayWidth(counts)
		spans = append(spans, Piece{text: strings.Repeat(" ", max(0, gap)), token: TokenMuted})
		spans = append(spans, countSpans(*parts.changes)...)
		return renderedRow{text: leftFit + strings.Repeat(" ", max(0, gap)) + counts, pieces: spans}
	}
	token := TokenMuted
	if parts.unsandboxed {
		token = TokenWarning
	}
	return plainRenderedRow(leftFit, token)
}

// StyledFooterRows keeps per-fragment colors for the renderer.
func StyledFooterRows(state *ClientState, width int, now time.Time) []renderedRow {
	return styledFooterRowsWithPreferences(state, state.Preferences, CurrentTheme(state.Preferences.Colors), width, now)
}

// PreviewFooterRows renders local draft preferences without saving them.
func PreviewFooterRows(state *ClientState, preferences Preferences, width int, now time.Time) []renderedRow {
	return styledFooterRowsWithPreferences(state, preferences, preferences.ThemeValue(), width, now)
}

func styledFooterRowsWithPreferences(state *ClientState, preferences Preferences, theme Theme, width int, now time.Time) []renderedRow {
	out := []renderedRow{styledLocationRow(state, width, now, theme)}
	if preferences.FooterDetails {
		out = append(out, metricRenderWithPreferences(state, preferences, width, now, theme.ASCII))
	}
	out = append(out, statusRender(state, width, theme.ASCII, now))
	return out
}

// Footer fetches. The worker runs no subprocess on the render path.

type gitSnapshot struct {
	Status  *GitStatus
	Changes *GitChanges
}

// GitRefresh wraps the shared latest-result worker.
type GitRefresh = Latest[string, gitSnapshot]

func newGitWorker() *GitRefresh {
	return NewLatest(func(workspace string) gitSnapshot {
		status := GitStatusUncached(workspace)
		var changes *GitChanges
		if status != nil {
			changes = GitChangesUncached(workspace)
		}
		return gitSnapshot{Status: status, Changes: changes}
	})
}

func (s *ClientState) footerWorker() *Latest[string, gitSnapshot] {
	if s.footerGit == nil {
		s.footerGit = newGitWorker()
	}
	return s.footerGit
}

func (s *ClientState) footerGitValue(workspace string) (gitSnapshot, bool) {
	if s.footerGit == nil {
		return gitSnapshot{}, false
	}
	return s.footerGit.Value(workspace)
}

// RefreshFooterGit polls the worker and queues only a new workspace input.
func (s *ClientState) RefreshFooterGit(now time.Time) bool {
	worker := s.footerWorker()
	if workspace, ok := snapshotString(s.Snapshot["workspace"]); ok && workspace != "" {
		return worker.Update(workspace, gitIdleInterval, now)
	}
	worker.Clear()
	return worker.Poll(now)
}

// ExpireFooterGit limits cached results to minAge until the next job starts.
func (s *ClientState) ExpireFooterGit(minAge time.Duration) {
	s.footerWorker().Expire(minAge)
}

func (s *ClientState) FooterGitDeadline(now time.Time) *time.Time {
	if s.footerGit == nil {
		return nil
	}
	return s.footerGit.Deadline(now)
}

// GitStatus is bounded branch and dirty metadata read from `.git` files.
type GitStatus struct {
	Branch   string
	Detached bool
	Unborn   bool
	Dirty    bool
	Changes  int
}

func (g GitStatus) Display() string {
	text := "git " + g.Branch
	if g.Unborn {
		text += " (unborn)"
	}
	if g.Dirty {
		text += "*"
		if g.Changes > 0 {
			text += " +" + strconv.Itoa(min(g.Changes, maxChanges))
		}
	}
	return text
}

// GitChanges is the bounded line-change summary.
type GitChanges struct {
	Added, Removed uint64
	Dirty          bool
}

func readBounded(path string, maximum int64) (string, bool) {
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > maximum {
		return "", false
	}
	file, err := os.Open(path)
	if err != nil {
		return "", false
	}
	defer closeQuietly(file)
	data, err := io.ReadAll(io.LimitReader(file, maximum+1))
	if err != nil || int64(len(data)) > maximum || !utf8.Valid(data) {
		return "", false
	}
	return string(data), true
}

func rustLines(text string) []string {
	text = strings.ReplaceAll(text, "\r\n", "\n")
	text = strings.TrimSuffix(text, "\n")
	if text == "" {
		return nil
	}
	return strings.Split(text, "\n")
}

func validRef(value string) bool {
	if value == "" || len(value) > 256 || strings.Contains(value, "..") || strings.HasPrefix(value, "/") || strings.Contains(value, "\\") {
		return false
	}
	for _, r := range value {
		if unicode.IsControl(r) {
			return false
		}
	}
	return true
}

func resolveGitDir(workspace string) (string, bool) {
	dotgit := filepath.Join(workspace, ".git")
	info, err := os.Lstat(dotgit)
	if err != nil || info.Mode()&os.ModeSymlink != 0 {
		return "", false
	}
	if info.IsDir() {
		return dotgit, true
	}
	if !info.Mode().IsRegular() {
		return "", false
	}
	text, ok := readBounded(dotgit, maxGitTextBytes)
	if !ok {
		return "", false
	}
	lines := rustLines(text)
	if len(lines) == 0 || !strings.HasPrefix(lines[0], "gitdir:") {
		return "", false
	}
	raw := strings.TrimSpace(strings.TrimPrefix(lines[0], "gitdir:"))
	if raw == "" {
		return "", false
	}
	path := raw
	if !filepath.IsAbs(path) {
		path = filepath.Join(workspace, path)
	}
	info, err = os.Lstat(path)
	if err != nil || info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return "", false
	}
	return path, true
}

func commonGitDir(gitDir string) (string, bool) {
	path := filepath.Join(gitDir, "commondir")
	if _, err := os.Stat(path); err != nil {
		if os.IsNotExist(err) {
			return gitDir, true
		}
		return "", false
	}
	text, ok := readBounded(path, maxGitTextBytes)
	if !ok {
		return "", false
	}
	raw := strings.TrimSpace(text)
	if raw == "" {
		return "", false
	}
	common := raw
	if !filepath.IsAbs(common) {
		common = filepath.Join(gitDir, common)
	}
	info, err := os.Lstat(common)
	if err != nil || info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return "", false
	}
	return common, true
}

func packedRefs(common string) (string, bool) {
	return readBounded(filepath.Join(common, "packed-refs"), maxPackedRefsBytes)
}

func refExists(gitDir, common, reference string) bool {
	if !validRef(reference) {
		return false
	}
	for _, root := range []string{gitDir, common} {
		if text, ok := readBounded(filepath.Join(root, reference), maxGitTextBytes); ok && strings.TrimSpace(text) != "" {
			return true
		}
	}
	if text, ok := packedRefs(common); ok {
		for _, line := range rustLines(text) {
			if strings.HasPrefix(line, "#") || strings.HasPrefix(line, "^") {
				continue
			}
			if _, name, found := strings.Cut(line, " "); found && name == reference {
				return true
			}
		}
	}
	return false
}

type scanEntryKind int

const (
	scanSkip scanEntryKind = iota
	scanDescend
	scanChanged
)

func scanEntry(entry os.DirEntry, depth int, indexTime time.Time) scanEntryKind {
	name := entry.Name()
	if name == ".git" || name == "target" || name == "node_modules" || name == ".agent-work" {
		return scanSkip
	}
	kind := entry.Type()
	if kind&os.ModeSymlink != 0 {
		return scanSkip
	}
	if kind.IsDir() {
		if depth < maxScanDepth {
			return scanDescend
		}
		return scanSkip
	}
	if kind.IsRegular() {
		info, err := entry.Info()
		if err == nil && info.ModTime().After(indexTime) {
			return scanChanged
		}
	}
	return scanSkip
}

func dirtyScan(workspace, gitDir string) (int, bool, bool) {
	indexInfo, err := os.Lstat(filepath.Join(gitDir, "index"))
	if err != nil || !indexInfo.Mode().IsRegular() {
		return 0, false, false
	}
	indexTime := indexInfo.ModTime()
	type directory struct {
		path  string
		depth int
	}
	stack := []directory{{workspace, 0}}
	visited, changes := 0, 0
	for len(stack) > 0 {
		current := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		entries, err := os.ReadDir(current.path)
		if err != nil {
			if current.depth == 0 {
				return 0, false, false
			}
			continue
		}
		for _, entry := range entries {
			visited++
			if visited > maxScanEntries || changes >= maxChanges {
				break
			}
			switch scanEntry(entry, current.depth, indexTime) {
			case scanDescend:
				stack = append(stack, directory{filepath.Join(current.path, entry.Name()), current.depth + 1})
			case scanChanged:
				changes++
			}
		}
		if visited > maxScanEntries || changes >= maxChanges {
			break
		}
	}
	return changes, changes > 0, true
}

// GitStatusUncached reads branch, detached/unborn and dirty state from files.
func GitStatusUncached(workspace string) *GitStatus {
	gitDir, ok := resolveGitDir(workspace)
	if !ok {
		return nil
	}
	common, ok := commonGitDir(gitDir)
	if !ok {
		return nil
	}
	head, ok := readBounded(filepath.Join(gitDir, "HEAD"), maxGitTextBytes)
	if !ok {
		return nil
	}
	head = strings.TrimSpace(head)
	var branch string
	var detached, unborn bool
	status := &GitStatus{}
	if strings.HasPrefix(head, "ref:") {
		reference := strings.TrimSpace(strings.TrimPrefix(head, "ref:"))
		if !validRef(reference) {
			return nil
		}
		ref, found := strings.CutPrefix(reference, "refs/heads/")
		if !found || ref == "" || len(ref) > maxBranchBytes {
			return nil
		}
		for _, r := range ref {
			if unicode.IsControl(r) {
				return nil
			}
		}
		branch = ref
		unborn = !refExists(gitDir, common, reference)
	} else if (len(head) == 40 || len(head) == 64) && allHex(head) {
		branch = strings.ToLower(head[:7])
		detached = true
	} else {
		return nil
	}
	status.Branch, status.Detached, status.Unborn = branch, detached, unborn
	if changes, dirty, ok := dirtyScan(workspace, gitDir); ok {
		status.Changes, status.Dirty = changes, dirty
	}
	return status
}

func allHex(value string) bool {
	for _, c := range []byte(value) {
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') && (c < 'A' || c > 'F') {
			return false
		}
	}
	return true
}

// ParseNumstat parses git diff --numstat output, binary entries as zero.
func ParseNumstat(data []byte) (uint64, uint64, bool) {
	if !utf8.Valid(data) {
		return 0, 0, false
	}
	var added, removed uint64
	for _, line := range rustLines(string(data)) {
		if line == "" {
			continue
		}
		fields := strings.SplitN(line, "\t", 3)
		if len(fields) < 3 {
			return 0, 0, false
		}
		parseField := func(value string) (uint64, bool) {
			if value == "-" {
				return 0, true
			}
			n, err := strconv.ParseUint(value, 10, 64)
			return n, err == nil
		}
		a, ok := parseField(fields[0])
		if !ok {
			return 0, 0, false
		}
		r, ok := parseField(fields[1])
		if !ok {
			return 0, 0, false
		}
		added = saturatingAdd(added, a)
		removed = saturatingAdd(removed, r)
	}
	return added, removed, true
}

type limitedBuffer struct {
	buffer   bytes.Buffer
	overflow bool
	limit    int
}

func (w *limitedBuffer) Write(data []byte) (int, error) {
	if w.buffer.Len()+len(data) > w.limit {
		room := w.limit - w.buffer.Len()
		if room > 0 {
			w.buffer.Write(data[:room])
		}
		w.overflow = true
		return len(data), nil
	}
	return w.buffer.Write(data)
}

func runGit(workspace string, arguments ...string) ([]byte, bool) {
	ctx, cancel := context.WithTimeout(context.Background(), gitTimeout)
	defer cancel()
	args := append([]string{"-c", "core.fsmonitor=false"}, arguments...)
	cmd := exec.CommandContext(ctx, "git", args...)
	cmd.Dir = workspace
	cmd.Env = append(os.Environ(), "GIT_OPTIONAL_LOCKS=0")
	cmd.Stdin = nil
	cmd.Stderr = nil
	output := &limitedBuffer{limit: maxGitStdout}
	cmd.Stdout = output
	cmd.WaitDelay = 10 * time.Millisecond
	if err := cmd.Run(); err != nil || ctx.Err() != nil || output.overflow {
		return nil, false
	}
	return output.buffer.Bytes(), true
}

func nulPaths(data []byte) ([]string, bool) {
	var paths []string
	for _, raw := range bytes.Split(data, []byte{0}) {
		if len(raw) == 0 {
			continue
		}
		if len(paths) >= maxChangeFiles {
			return nil, false
		}
		if !utf8.Valid(raw) {
			return nil, false
		}
		text := string(raw)
		if filepath.IsAbs(text) {
			return nil, false
		}
		for _, segment := range strings.Split(text, "/") {
			if segment == ".." {
				return nil, false
			}
		}
		if strings.HasPrefix(text, "\\") {
			return nil, false
		}
		paths = append(paths, text)
	}
	return paths, true
}

func countFileLines(path string, maximum int64) (uint64, bool) {
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > maximum {
		return 0, false
	}
	file, err := os.Open(path)
	if err != nil {
		return 0, false
	}
	defer closeQuietly(file)
	data, err := io.ReadAll(io.LimitReader(file, maximum+1))
	if err != nil || int64(len(data)) > maximum {
		return 0, false
	}
	if bytes.IndexByte(data, 0) >= 0 || len(data) == 0 {
		return 0, true
	}
	newlines := uint64(bytes.Count(data, []byte{'\n'}))
	if !bytes.HasSuffix(data, []byte{'\n'}) {
		newlines++
	}
	return newlines, true
}

func countPaths(workspace string, paths []string) (uint64, bool) {
	total := uint64(0)
	for _, path := range paths {
		lines, ok := countFileLines(filepath.Join(workspace, path), maxChangeFileBytes)
		if !ok {
			return 0, false
		}
		total = saturatingAdd(total, lines)
	}
	return total, true
}

func untrackedAdditions(workspace string) (uint64, bool) {
	data, ok := runGit(workspace, "ls-files", "--others", "--exclude-standard", "-z")
	if !ok {
		return 0, false
	}
	paths, ok := nulPaths(data)
	if !ok {
		return 0, false
	}
	return countPaths(workspace, paths)
}

func trackedAdditions(workspace string) (uint64, bool) {
	data, ok := runGit(workspace, "ls-files", "-z")
	if !ok {
		return 0, false
	}
	paths, ok := nulPaths(data)
	if !ok {
		return 0, false
	}
	return countPaths(workspace, paths)
}

// GitChangesUncached counts tracked and untracked line changes within bounds.
func GitChangesUncached(workspace string) *GitChanges {
	var added, removed uint64
	var ok bool
	if data, found := runGit(workspace, "diff", "--numstat", "--no-ext-diff", "--no-textconv", "HEAD", "--"); found {
		added, removed, ok = ParseNumstat(data)
		if !ok {
			return nil
		}
	} else {
		status := GitStatusUncached(workspace)
		if status == nil || !status.Unborn {
			return nil
		}
		added, ok = trackedAdditions(workspace)
		if !ok {
			return nil
		}
	}
	untracked, ok := untrackedAdditions(workspace)
	if !ok {
		return nil
	}
	added = saturatingAdd(added, untracked)
	return &GitChanges{Added: added, Removed: removed, Dirty: added > 0 || removed > 0}
}

type cacheEntry[T any] struct {
	stamp time.Time
	value T
}

var changesCacheMutex sync.Mutex
var changesCache = map[string]cacheEntry[GitChanges]{}
var statusCacheMutex sync.Mutex
var statusCache = map[string]cacheEntry[GitStatus]{}

// GitChangesAt caches change counts for the 750 ms workspace TTL.
func GitChangesAt(workspace string, now time.Time) *GitChanges {
	changesCacheMutex.Lock()
	if entry, ok := changesCache[workspace]; ok && now.Sub(entry.stamp) < gitChangesTTL {
		value := entry.value
		changesCacheMutex.Unlock()
		return &value
	}
	changesCacheMutex.Unlock()
	changes := GitChangesUncached(workspace)
	if changes == nil {
		return nil
	}
	changesCacheMutex.Lock()
	if len(changesCache) >= maxChangesCache {
		for key, entry := range changesCache {
			if now.Sub(entry.stamp) >= gitChangesTTL {
				delete(changesCache, key)
			}
		}
		if len(changesCache) >= maxChangesCache {
			clear(changesCache)
		}
	}
	changesCache[workspace] = cacheEntry[GitChanges]{stamp: now, value: *changes}
	changesCacheMutex.Unlock()
	return changes
}

func ReadGitChanges(workspace string) *GitChanges {
	return GitChangesAt(workspace, time.Now())
}

// GitStatusAt caches branch metadata for the 750 ms workspace TTL.
func GitStatusAt(workspace string, now time.Time) *GitStatus {
	statusCacheMutex.Lock()
	if entry, ok := statusCache[workspace]; ok && now.Sub(entry.stamp) < gitChangesTTL {
		value := entry.value
		statusCacheMutex.Unlock()
		return &value
	}
	statusCacheMutex.Unlock()
	status := GitStatusUncached(workspace)
	if status == nil {
		return nil
	}
	statusCacheMutex.Lock()
	if len(statusCache) >= maxStatusCache {
		for key, entry := range statusCache {
			if now.Sub(entry.stamp) >= gitChangesTTL {
				delete(statusCache, key)
			}
		}
		if len(statusCache) >= maxStatusCache {
			clear(statusCache)
		}
	}
	statusCache[workspace] = cacheEntry[GitStatus]{stamp: now, value: *status}
	statusCacheMutex.Unlock()
	return status
}

func ReadGitStatus(workspace string) *GitStatus {
	return GitStatusAt(workspace, time.Now())
}
