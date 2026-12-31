package models

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// quotaServer answers every path with one reply and records the last headers.
func quotaServer(t *testing.T, status int, body string, headers http.Header) (QuotaClient, string) {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if headers != nil {
			for name, values := range r.Header {
				headers[name] = values
			}
		}
		if status == http.StatusFound {
			w.Header().Set("Location", "http://127.0.0.1:9/elsewhere")
		}
		w.WriteHeader(status)
		testutil.Write(t, w, body)
	}))
	t.Cleanup(server.Close)
	return fixedQuotaClient(server.URL), server.URL
}

func fixedQuotaClient(url string) QuotaClient { return QuotaClient{url, url, url, url, url} }

func oauthCredential(token string) Credential {
	account := "account-123"
	return Credential{OAuth: &OAuthCredential{Access: NewSecret(token), Refresh: NewSecret("refresh-secret"), AccountID: &account}}
}

func TestQuotaProductionEndpointsAreFixedAndSecure(t *testing.T) {
	client := NewQuotaClient()
	got := []string{client.codex, client.claude, client.openCodeGo, client.commandCode}
	want := []string{
		"https://chatgpt.com/backend-api/wham/usage", "https://api.anthropic.com/api/oauth/usage",
		"https://opencode.ai/inference/go/v1/usage", "https://api.commandcode.ai/v1/billing/credits",
	}
	if !slices.Equal(got, want) || !strings.HasPrefix(client.claudeProfile, "https://") {
		t.Error(got, client.claudeProfile)
	}
}

func TestQuotaWindowsAndRequestHeaders(t *testing.T) {
	for _, test := range []struct {
		name       string
		kind       Kind
		credential Credential
		body, want string
		headers    map[string]string
	}{
		{"codex slots by bounded seconds", Codex, oauthCredential("codex-token"),
			`{"rate_limit":{"primary_window":{"used_percent":5,"limit_window_seconds":21600,"reset_at":1767323045},
			"secondary_window":{"used_percent":80,"limit_window_seconds":518400,"reset_at":9}},
			"additional_rate_limits":[{"used_percent":99,"limit_window_seconds":2592000,"reset_at":99}]}`,
			`{"five_hour":{"remaining_percent":95,"resets_at":1767323045},"monthly":null,"weekly":{"remaining_percent":20,"resets_at":9}}`,
			map[string]string{"Authorization": "Bearer codex-token", "Chatgpt-Account-Id": "account-123", "Originator": "spore", "Accept": "application/json"}},
		{"codex unknown size keeps the position", Codex, oauthCredential("t"),
			`{"rate_limit":{"primary_window":{"used_percent":25,"limit_window_seconds":21601},"secondary_window":{"used_percent":75,"limit_window_seconds":2419199}}}`,
			`{"five_hour":{"remaining_percent":75,"resets_at":0},"monthly":null,"weekly":{"remaining_percent":25,"resets_at":0}}`, nil},
		{"codex missing sizes", Codex, oauthCredential("t"),
			`{"rate_limit":{"primary_window":{"used_percent":25},"secondary_window":{"used_percent":75,"limit_window_seconds":2419200}}}`,
			`{"five_hour":{"remaining_percent":75,"resets_at":0},"monthly":{"remaining_percent":25,"resets_at":0},"weekly":null}`, nil},
		{"claude", Claude, oauthCredential("claude-token"),
			`{"limits":[{"kind":"session","percent":12.5,"resets_at":"2026-01-02T03:04:05Z"},
			{"kind":"weekly_all","percent":100,"resets_at":"2026-01-03T00:00:00.123Z"},
			{"kind":"monthly_all","percent":50,"resets_at":"not-a-date"},
			{"kind":"session","percent":-1,"resets_at":"2026-01-02T03:04:05Z"},
			{"kind":"monthly","resets_at":"2026-01-02T03:04:05Z"},{"kind":"unknown","percent":0}]}`,
			`{"five_hour":{"remaining_percent":88,"resets_at":1767323045},"monthly":{"remaining_percent":50,"resets_at":0},"weekly":{"remaining_percent":0,"resets_at":1767398400}}`,
			map[string]string{"Authorization": "Bearer claude-token", "Anthropic-Beta": "oauth-2025-04-20", "Accept": "application/json"}},
		{"opencode go oauth", OpenCodeGo, oauthCredential("go-token"),
			`{"usage":{"rolling":{"status":"ok","percent":30,"resetsAt":"2026-01-02T03:04:05Z"},
			"weekly":{"status":"ok","percent":100,"resetsAt":"2026-01-03T00:00:00Z"},"monthly":{"status":"ok","percent":50,"resetsAt":"bad"}}}`,
			`{"five_hour":{"remaining_percent":70,"resets_at":1767323045},"monthly":{"remaining_percent":50,"resets_at":0},"weekly":{"remaining_percent":0,"resets_at":1767398400}}`,
			map[string]string{"Authorization": "Bearer go-token"}},
		{"opencode go key rate limited", OpenCodeGo, NewAPIKey("go-key"),
			`{"usage":{"rolling":{"status":"rate-limited","resetsAt":"2026-01-02T03:04:05Z"}}}`,
			`{"five_hour":{"remaining_percent":0,"resets_at":1767323045},"monthly":null,"weekly":null}`,
			map[string]string{"Authorization": "Bearer go-key"}},
		{"command code", CommandCode, NewAPIKey("cc-key"),
			`{"windowLimits":{"fiveHour":{"used":25,"cap":100,"resetAt":1767323045000},"weekly":{"used":100,"cap":100,"resetAt":1768000000000}}}`,
			`{"five_hour":{"remaining_percent":75,"resets_at":1767323045},"monthly":null,"weekly":{"remaining_percent":0,"resets_at":1768000000}}`,
			map[string]string{"X-Api-Key": "cc-key"}},
		{"command code without window", CommandCodeSub, NewAPIKey("k"), `{"credits":{"monthlyCredits":10}}`,
			`{"five_hour":null,"monthly":null,"weekly":null}`, nil},
		{"command code zero cap", CommandCodeSub, NewAPIKey("k"), `{"windowLimits":{"fiveHour":{"used":3,"cap":0}}}`,
			`{"five_hour":null,"monthly":null,"weekly":null}`, nil},
		{"command code text count", CommandCodeSub, NewAPIKey("k"), `{"windowLimits":{"fiveHour":{"used":"3","cap":100}}}`,
			`{"five_hour":null,"monthly":null,"weekly":null}`, nil},
	} {
		sent := http.Header{}
		client, _ := quotaServer(t, 200, test.body, sent)
		quota, err := client.Fetch(t.Context(), test.kind, test.credential)
		got, _ := protocol.Encode(quota)
		if err != nil || string(got) != test.want {
			t.Errorf("%s: %s %v", test.name, got, err)
		}
		for name, want := range test.headers {
			if sent.Get(name) != want {
				t.Error(test.name, name, sent.Get(name))
			}
		}
	}
}

func TestQuotaRelativeReset(t *testing.T) {
	client, _ := quotaServer(t, 200, `{"rate_limit":{"primary_window":{"used_percent":80,"reset_at":0,"reset_after_seconds":120}}}`, nil)
	before := Now()
	quota, err := client.Fetch(t.Context(), Codex, oauthCredential("t"))
	if err != nil || quota.FiveHour == nil || quota.FiveHour.ResetsAt < before+120 || quota.FiveHour.ResetsAt > Now()+120 {
		t.Error(quota.FiveHour, err)
	}
}

func TestQuotaTimestamps(t *testing.T) {
	for text, want := range map[string]uint64{
		"1970-01-01T00:00:00Z": 0, "2026-01-02T03:04:05Z": 1_767_323_045, "2024-02-29T23:59:59Z": 1_709_251_199,
		"2026-01-02T03:04:05.123456789Z": 1_767_323_045,
		"":                               0, "2026-02-29T00:00:00Z": 0, "2026-01-02T03:04:05": 0, "2026-01-02T03:04:05+00:00": 0,
		"2026-01-02T03:04:05.Z": 0, "2026-01-02T03:04:05.1234567890Z": 0, "2026-13-02T03:04:05Z": 0, "0000-01-01T00:00:00Z": 0,
	} {
		if got := parseISO8601(text); got != want {
			t.Error(text, got)
		}
	}
}

func TestQuotaUnsupportedRoutesMakeNoRequest(t *testing.T) {
	client := fixedQuotaClient("http://127.0.0.1:1/usage")
	for _, test := range []struct {
		kind       Kind
		credential Credential
	}{
		{Codex, NewAPIKey("key")}, {Claude, NewAPIKey("key")}, {OpenAI, oauthCredential("t")},
		{Anthropic, oauthCredential("t")}, {OpenCode, oauthCredential("t")},
	} {
		if quota, err := client.Fetch(t.Context(), test.kind, test.credential); err != nil || quota != (AccountQuota{}) {
			t.Error(test.kind, quota, err)
		}
	}
}

func TestQuotaFailuresAreTypedAndPrivate(t *testing.T) {
	const secret = "sk-super-secret-token"
	credential := oauthCredential(secret)
	private := func(err error, url string) {
		t.Helper()
		for _, hidden := range []string{secret, "refresh-secret", "password", url} {
			if strings.Contains(err.Error(), hidden) {
				t.Error("error shows", hidden, err)
			}
		}
	}
	for _, test := range []struct {
		status int
		kind   Kind
		body   string
		want   error
	}{
		{401, Codex, "", QuotaStatusError(401)},
		{429, Codex, "", QuotaStatusError(429)},
		{500, Codex, `{"error":"` + secret + `"}`, QuotaStatusError(500)},
		{302, Claude, "", QuotaStatusError(302)},
		{200, Claude, "not json " + secret, ErrQuotaInvalid},
		{200, OpenCodeGo, strings.Repeat("x", maxQuotaBytes+1), ErrQuotaInvalid},
	} {
		client, url := quotaServer(t, test.status, test.body, nil)
		_, err := client.Fetch(t.Context(), test.kind, credential)
		if !errors.Is(err, test.want) {
			t.Fatal(test.status, err)
		}
		private(err, url)
	}
	url := "http://user:password@127.0.0.1:1/usage"
	_, err := fixedQuotaClient(url).Fetch(t.Context(), Claude, credential)
	if err != ErrQuotaNetwork {
		t.Fatal(err)
	}
	private(err, url)
}

func TestQuotaCancellationStopsAnInFlightRequest(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	server := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		cancel()
		<-r.Context().Done()
	}))
	defer server.Close()
	if _, err := fixedQuotaClient(server.URL).Fetch(ctx, Claude, oauthCredential("t")); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
}
