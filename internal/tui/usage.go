package tui

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	usageRowLimit = 1024
	quotaInterval = time.Minute
)

type usageRow struct {
	account        protocol.UsageAccount
	provider, name string
}

// usageRows keeps only display fields. It groups providers and puts the active
// account first, then errors and quota warnings.
func usageRows(accounts []protocol.UsageAccount) []usageRow {
	var rows []usageRow
	for _, account := range accounts[:min(len(accounts), usageRowLimit)] {
		provider := []rune(strings.Join(textLines(Sanitize(account.Provider)), ""))
		rows = append(rows, usageRow{account: account,
			provider: firstOf(strings.TrimSpace(string(provider[:min(len(provider), 64)])), "unknown"),
			name:     accountLabel(protocol.AccountSummary{Label: account.Label, AccountID: account.AccountID})})
	}
	rank := func(status protocol.AccountStatus) int {
		switch status {
		case protocol.AccountError:
			return 0
		case protocol.AccountQuotaExhausted:
			return 1
		}
		return 2
	}
	active := func(row usageRow) int {
		if row.account.Active {
			return 0
		}
		return 1
	}
	slices.SortStableFunc(rows, func(x, y usageRow) int {
		return cmp.Or(strings.Compare(x.provider, y.provider), active(x)-active(y),
			rank(x.account.Status)-rank(y.account.Status),
			strings.Compare(strings.ToLower(x.name), strings.ToLower(y.name)), strings.Compare(x.name, y.name))
	})
	return rows
}

func compactUsage(tokens uint64) string {
	switch {
	case tokens < 1_000:
		return strconv.FormatUint(tokens, 10)
	case tokens < 1_000_000:
		return fmt.Sprintf("%.1fk", float64(tokens)/1_000)
	}
	return fmt.Sprintf("%.1fM", float64(tokens)/1_000_000)
}

func shortDuration(seconds uint64) string {
	switch {
	case seconds < 60:
		return fmt.Sprintf("%ds", seconds)
	case seconds < 3600:
		return fmt.Sprintf("%dm", seconds/60)
	case seconds < 86400:
		if minutes := seconds % 3600 / 60; minutes > 0 {
			return fmt.Sprintf("%dh %dm", seconds/3600, minutes)
		}
		return fmt.Sprintf("%dh", seconds/3600)
	}
	if hours := seconds % 86400 / 3600; hours > 0 {
		return fmt.Sprintf("%dd %dh", seconds/86400, hours)
	}
	return fmt.Sprintf("%dd", seconds/86400)
}

func usageReset(deadline, now uint64) string {
	switch {
	case deadline == 0:
		return "unknown"
	case deadline <= now:
		return "ready"
	}
	return "in " + shortDuration(deadline-now)
}

// deadline is the soonest window reset. The cooldown is the fallback.
func (r usageRow) deadline() uint64 {
	var soonest uint64
	q := r.account.Quota
	for _, window := range []*protocol.QuotaWindow{q.FiveHour, q.Weekly, q.Monthly} {
		if window != nil && window.ResetsAt > 0 && (soonest == 0 || window.ResetsAt < soonest) {
			soonest = window.ResetsAt
		}
	}
	return cmp.Or(soonest, r.account.CooldownUntil)
}

func (r usageRow) details(width int, now uint64, ascii bool) []string {
	q := r.account.Quota
	var resets []string
	for index, window := range []*protocol.QuotaWindow{q.FiveHour, q.Weekly, q.Monthly} {
		label := []string{"5h", "7d", "30d"}[index]
		switch {
		case window == nil:
			label += " -"
		case window.ResetsAt == 0:
			label += " unknown"
		case window.ResetsAt <= now:
			label += " ready"
		default:
			label += " resets in " + shortDuration(window.ResetsAt-now)
		}
		resets = append(resets, label)
	}
	first := "last used " + lastUsed(r.account.LastUsedAt, now) + " · " + strings.Join(resets, " · ")
	if r.account.QuotaError != nil {
		first = "quota unavailable: " + *r.account.QuotaError + " · " + first
	}
	stats := func(label string, s protocol.UsageStats) string {
		return fmt.Sprintf("%s: %d interactions · input %s · output %s", label, s.Interactions, compactUsage(s.InputTokens), compactUsage(s.OutputTokens))
	}
	lines := []string{first, stats("7d", r.account.Local.SevenDays), stats("30d", r.account.Local.ThirtyDays)}
	for index := range lines {
		lines[index] = ellipsize("  "+lines[index], width, ascii)
	}
	return lines
}

// usageColumns are the cell widths. Zero drops a column. Columns drop from the
// right as space shrinks, and the quota columns stay longest.
type usageColumns struct {
	provider, account, kind, quota, reset, status, expires int
}

func newUsageColumns(width int) usageColumns {
	var c usageColumns
	switch {
	case width >= 88:
		c = usageColumns{provider: 12, kind: 7, reset: 10, status: 7, expires: 9, quota: 5}
	case width >= 72:
		c = usageColumns{provider: 12, kind: 7, reset: 10, status: 7, quota: 5}
	case width >= 56:
		c = usageColumns{provider: 10, kind: 7, reset: 10, quota: 4}
	case width >= 46:
		c = usageColumns{kind: 5, reset: 8, quota: 4}
	case width >= 30:
		c = usageColumns{kind: 5, quota: 4}
	default:
		c = usageColumns{quota: 4}
	}
	// Every cell has one space before it.
	fixed, count := 2+3*c.quota, 4
	for _, cell := range []int{c.provider, c.kind, c.reset, c.status, c.expires} {
		if cell > 0 {
			fixed, count = fixed+cell, count+1
		}
	}
	c.account = min(max(width-fixed-count, 4), 28)
	return c
}

func (c usageColumns) line(prefix string, cells [8]string, width int, ascii bool) string {
	text := prefix
	for index, size := range []int{c.provider, c.account, c.kind, c.quota, c.quota, c.quota, c.reset, c.status} {
		if size > 0 {
			cell := ellipsize(cells[index], size, ascii)
			text += " " + cell + strings.Repeat(" ", max(0, size-DisplayWidth(cell)))
		}
	}
	return text
}

func (c usageColumns) header(width int, ascii bool) string {
	text := c.line("  ", [8]string{"Provider", "Account", "Type", "5h", "7d", "30d", "Reset", "Status"}, width, ascii)
	if c.expires > 0 {
		text += " Expires" + strings.Repeat(" ", c.expires-len("Expires"))
	}
	return ellipsize(text, width, ascii)
}

func (c usageColumns) row(r usageRow, width int, selected bool, now uint64, ascii bool) string {
	prefix, mark := " ", " "
	if selected {
		prefix = "▸"
		if ascii {
			prefix = ">"
		}
	}
	if r.account.Active {
		mark = "✓"
		if ascii {
			mark = "*"
		}
	}
	kind, status := "OAuth", "ok"
	if r.account.Kind == protocol.AccountAPIKey {
		kind = "API key"
	}
	switch {
	case r.account.QuotaError != nil:
		status = "unavail"
	case r.account.Status == protocol.AccountError:
		status = "error"
	case r.account.Status == protocol.AccountQuotaExhausted:
		status = "quota"
	}
	percent := func(window *protocol.QuotaWindow) string {
		if window == nil {
			return "-"
		}
		return fmt.Sprintf("%d%%", window.RemainingPercent)
	}
	q := r.account.Quota
	text := c.line(prefix+mark, [8]string{r.provider, r.name, kind, percent(q.FiveHour), percent(q.Weekly), percent(q.Monthly), usageReset(r.deadline(), now), status}, width, ascii)
	if c.expires > 0 {
		expires := "—"
		if at := r.account.ExpiresAt; at != nil {
			expires = "expired"
			if *at > now {
				expires = "in " + shortDuration(*at-now)
			}
		}
		expires = ellipsize(expires, c.expires, ascii)
		text += " " + expires + strings.Repeat(" ", max(0, c.expires-DisplayWidth(expires)))
	}
	return ellipsize(text, width, ascii)
}

// drawUsage draws the account rows in an area and returns their click targets.
func (a *app) drawUsage(area Rect, theme Theme, rows []usageRow, selected, open int, footer string) []hit {
	p := pane{a.canvas, area, theme.ASCII}
	muted := theme.Style(TokenMuted)
	if area.Width < 24 || area.Height < 4 {
		p.text(0, "Resize terminal. Esc closes.", muted)
		return nil
	}
	columns := newUsageColumns(area.Width)
	p.text(0, columns.header(area.Width, theme.ASCII), muted)
	p.text(area.Height-1, footer, muted)
	if len(rows) == 0 {
		p.text(1, "No accounts signed in.", muted)
		return nil
	}
	now := uint64(time.Now().Unix())
	capacity := max(1, area.Height-2)
	selected = min(selected, len(rows)-1)
	height := func(row int) int {
		if row == open {
			return 4
		}
		return 1
	}
	// Keep the whole block of the selected row visible.
	start, used := selected, height(selected)
	for start > 0 && used+height(start-1) <= capacity {
		start--
		used += height(start)
	}
	var hits []hit
	line := 0
	for index := start; index < len(rows) && line < capacity; index++ {
		row := rows[index]
		style := theme.Style([]Token{TokenEmerald, TokenWarning, TokenError}[row.account.Status])
		if index == selected {
			style = theme.Selected()
		}
		p.text(line+1, columns.row(row, area.Width, index == selected, now, theme.ASCII), style)
		hits = append(hits, hit{index, p.rowRect(line + 1)})
		line++
		if index == open {
			for _, detail := range row.details(area.Width, now, theme.ASCII) {
				if line < capacity {
					p.text(line+1, detail, muted)
					line++
				}
			}
		}
	}
	return hits
}

func parseUsage(raw jsontext.Value) ([]protocol.UsageAccount, bool) {
	var accounts []protocol.UsageAccount
	if raw.Kind() != '[' || json.Unmarshal(raw, &accounts) != nil {
		return nil, false
	}
	return accounts, true
}

// quotaRoute is the route whose quota was last requested.
type quotaRoute struct {
	provider, account string
	due               time.Time
	pending           bool
}

// refreshQuota reads usage after a route change and then once a minute. A
// failure keeps the last values.
func (a *app) refreshQuota(now time.Time) {
	s := a.state
	if !s.Ready {
		// A restarting server never answers the old request.
		a.quota.pending = false
		return
	}
	provider := stringValue(s.Snapshot["provider"])
	account := stringValue(s.Snapshot["account"])
	if a.quota.pending || provider == "" ||
		provider == a.quota.provider && account == a.quota.account && now.Before(a.quota.due) {
		return
	}
	requested := a.requested
	if a.request(protocol.UsageCommand{}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		a.quota.pending = false
		if accounts, ok := parseUsage(value["accounts"]); ok && failure == "" {
			s.RememberQuota(accounts)
		}
	}) {
		a.quota = quotaRoute{provider, account, now.Add(quotaInterval), true}
	}
	// A background read does not count as the request of the user.
	a.requested = requested
}
