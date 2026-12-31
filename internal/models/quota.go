package models

// Bounded quota requests for stored accounts. A provider can only fill the
// three windows. Every failure has a fixed text.

import (
	"context"
	"errors"
	"math"
	"net/url"
	"regexp"
	"strconv"
	"time"
)

const maxQuotaBytes = 64 << 10

// QuotaWindow is one reported window. A zero reset time is unknown.
type QuotaWindow struct {
	RemainingPercent uint8  `json:"remaining_percent"`
	ResetsAt         uint64 `json:"resets_at"`
}

// AccountQuota holds the windows that Spore can show.
type AccountQuota struct {
	FiveHour *QuotaWindow `json:"five_hour"`
	Weekly   *QuotaWindow `json:"weekly"`
	Monthly  *QuotaWindow `json:"monthly"`
}

// Quota request failures.
var (
	ErrQuotaUnavailable = errors.New("quota endpoint is unavailable")
	ErrQuotaNetwork     = errors.New("quota request failed: network error")
	ErrQuotaInvalid     = errors.New("quota response is invalid")
)

// QuotaStatusError is an HTTP status of a quota request.
type QuotaStatusError int

func (e QuotaStatusError) Error() string {
	return "quota request failed with HTTP status " + strconv.Itoa(int(e))
}

// QuotaClient reads quota windows from fixed endpoints.
type QuotaClient struct {
	codex, claude, openCodeGo, commandCode, claudeProfile string
}

// NewQuotaClient returns a client for the provider endpoints.
func NewQuotaClient() QuotaClient {
	return QuotaClient{
		codex:         "https://chatgpt.com/backend-api/wham/usage",
		claude:        "https://api.anthropic.com/api/oauth/usage",
		openCodeGo:    "https://opencode.ai/inference/go/v1/usage",
		commandCode:   "https://api.commandcode.ai/v1/billing/credits",
		claudeProfile: "https://api.anthropic.com/api/oauth/profile",
	}
}

// Fetch reads the windows of one account. A route without a quota endpoint
// gives no windows.
func (c QuotaClient) Fetch(ctx context.Context, kind Kind, credential Credential) (AccountQuota, error) {
	if ctx.Err() != nil {
		return AccountQuota{}, ErrCancelled
	}
	oauth, token := credential.OAuth != nil, credential.token()
	switch {
	case kind == Codex && oauth:
		headers := map[string]string{"Authorization": "Bearer " + token, "originator": "spore"}
		if id := credential.OAuth.AccountID; id != nil {
			headers["chatgpt-account-id"] = *id
		}
		return c.quota(ctx, c.codex, headers, func(v value) AccountQuota { return codexQuota(v, Now()) })
	case kind == Claude && oauth:
		return c.quota(ctx, c.claude, claudeHeaders(token), claudeQuota)
	case kind == OpenCodeGo:
		return c.quota(ctx, c.openCodeGo, map[string]string{"Authorization": "Bearer " + token}, openCodeQuota)
	case kind.IsCommandCode() && !oauth:
		return c.quota(ctx, c.commandCode, map[string]string{"x-api-key": token}, commandCodeQuota)
	}
	return AccountQuota{}, nil
}

func claudeHeaders(token string) map[string]string {
	return map[string]string{"Authorization": "Bearer " + token, "anthropic-beta": "oauth-2025-04-20"}
}

// ProfileEmail is the email of a Claude subscription account.
func (c QuotaClient) ProfileEmail(ctx context.Context, kind Kind, credential Credential) (string, bool) {
	if kind != Claude || credential.OAuth == nil {
		return "", false
	}
	body, err := c.get(ctx, c.claudeProfile, claudeHeaders(credential.token()))
	if err != nil {
		return "", false
	}
	v, err := parseValue(body)
	if err != nil {
		return "", false
	}
	email, ok := v.get("account", "email").str()
	if !ok {
		email, ok = v.get("account", "email_address").str()
	}
	return email, ok && ValidEmail(email)
}

func (c QuotaClient) quota(ctx context.Context, endpoint string, headers map[string]string, parse func(value) AccountQuota) (AccountQuota, error) {
	body, err := c.get(ctx, endpoint, headers)
	if err != nil {
		return AccountQuota{}, err
	}
	v, err := parseValue(body)
	if err != nil {
		return AccountQuota{}, ErrQuotaInvalid
	}
	return parse(v), nil
}

func (c QuotaClient) get(ctx context.Context, endpoint string, headers map[string]string) (result []byte, failure error) {
	if _, err := url.Parse(endpoint); err != nil {
		return nil, ErrQuotaUnavailable
	}
	request, err := getRequest(ctx, endpoint)
	if err != nil {
		return nil, ErrQuotaUnavailable
	}
	for name, text := range headers {
		request.Header.Set(name, text)
	}
	response, err := boundedClient(5*time.Second, nil).Do(request)
	if err != nil {
		if ctx.Err() != nil {
			return nil, ErrCancelled
		}
		return nil, ErrQuotaNetwork
	}
	defer closeResponse(response.Body, &failure, ErrQuotaNetwork)
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return nil, QuotaStatusError(response.StatusCode)
	}
	body, err := readBounded(ctx, response, maxQuotaBytes)
	switch err {
	case errBodyTooLarge:
		return nil, ErrQuotaInvalid
	case errBodyRead:
		return nil, ErrQuotaNetwork
	}
	return body, err
}

func remainingFromUsed(used float64) uint8 { return uint8(min(max(math.Round(100-used), 0), 100)) }

func codexQuota(v value, now uint64) AccountQuota {
	var out AccountQuota
	for i, key := range []string{"primary_window", "secondary_window"} {
		window := v.get("rate_limit", key)
		used, ok := window.get("used_percent").float()
		if !ok {
			continue
		}
		parsed := &QuotaWindow{RemainingPercent: remainingFromUsed(used)}
		if at := window.get("reset_at").number(); at > 0 {
			parsed.ResetsAt = at
		} else if seconds := window.get("reset_after_seconds").number(); seconds > 0 {
			parsed.ResetsAt = addSaturated(now, seconds)
		}
		slot := []*(*QuotaWindow){&out.FiveHour, &out.Weekly}[i]
		if seconds, ok := window.get("limit_window_seconds").uint(); ok {
			switch {
			case seconds <= 21_600:
				slot = &out.FiveHour
			case seconds >= 2_419_200:
				slot = &out.Monthly
			case seconds >= 518_400:
				slot = &out.Weekly
			}
		}
		*slot = parsed
	}
	return out
}

func claudeQuota(v value) AccountQuota {
	var out AccountQuota
	for _, limit := range v.get("limits").items() {
		var slot **QuotaWindow
		switch limit.get("kind").text() {
		case "session":
			slot = &out.FiveHour
		case "weekly_all":
			slot = &out.Weekly
		case "monthly", "monthly_all":
			slot = &out.Monthly
		default:
			continue
		}
		percent, ok := limit.get("percent").float()
		if !ok || percent < 0 {
			continue
		}
		*slot = &QuotaWindow{remainingFromUsed(percent), parseISO8601(limit.get("resets_at").text())}
	}
	return out
}

func openCodeWindow(v value) *QuotaWindow {
	out := &QuotaWindow{ResetsAt: parseISO8601(v.get("resetsAt").text())}
	if v.get("status").text() != "rate-limited" {
		percent, ok := v.get("percent").float()
		if !ok || percent < 0 {
			return nil
		}
		out.RemainingPercent = remainingFromUsed(percent)
	}
	return out
}

func openCodeQuota(v value) AccountQuota {
	usage := v.get("usage")
	return AccountQuota{openCodeWindow(usage.get("rolling")), openCodeWindow(usage.get("weekly")), openCodeWindow(usage.get("monthly"))}
}

// commandCodeWindow reads used and cap counts. resetAt is epoch milliseconds.
func commandCodeWindow(v value) *QuotaWindow {
	used, okUsed := v.get("used").float()
	limit, okCap := v.get("cap").float()
	if !okUsed || !okCap || used < 0 || limit <= 0 {
		return nil
	}
	out := &QuotaWindow{RemainingPercent: remainingFromUsed(min(used/limit*100, 100))}
	if millis, ok := v.get("resetAt").float(); ok && millis > 0 {
		out.ResetsAt = uint64(min(millis/1000, math.MaxInt64))
	}
	return out
}

func commandCodeQuota(v value) AccountQuota {
	limits := v.get("windowLimits")
	return AccountQuota{FiveHour: commandCodeWindow(limits.get("fiveHour")), Weekly: commandCodeWindow(limits.get("weekly"))}
}

var iso8601 = regexp.MustCompile(`^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$`)

// parseISO8601 reads a UTC time. It returns zero for any other shape.
func parseISO8601(text string) uint64 {
	if !iso8601.MatchString(text) || text[:4] == "0000" {
		return 0
	}
	at, err := time.Parse("2006-01-02T15:04:05", text[:19])
	if err != nil || at.Unix() < 0 {
		return 0
	}
	return uint64(at.Unix())
}
