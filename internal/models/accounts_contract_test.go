package models

import (
	"context"
	"encoding/base64"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strconv"
	"strings"
	"testing"
)

func pool(t *testing.T) CredentialStore {
	t.Helper()
	return CredentialStore{Path: t.TempDir() + "/auth.json"}
}

func login(access string) Credential {
	return Credential{OAuth: &OAuthCredential{Access: NewSecret(access), Refresh: NewSecret(access + "-refresh"), ExpiresAt: Now() + 3600}}
}

func addLogins(t *testing.T, store CredentialStore, provider string, tokens ...string) []string {
	t.Helper()
	ids := []string{}
	for _, token := range tokens {
		account, err := store.AddAccount(provider, login(token), nil)
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, account.ID)
	}
	return ids
}

func snap(t *testing.T, store CredentialStore) Snapshot {
	t.Helper()
	s, err := store.Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func activeID(t *testing.T, store CredentialStore, provider string, at uint64) string {
	t.Helper()
	account, _ := snap(t, store).Active(provider, at)
	return account.ID
}

func must(t *testing.T, errs ...error) {
	t.Helper()
	for _, err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
}

func writeStore(t *testing.T, store CredentialStore, text string) {
	t.Helper()
	must(t, os.WriteFile(store.Path, []byte(text), 0o600), os.Chmod(store.Path, 0o600))
}

func TestAccountStoreMigratesProviderKeys(t *testing.T) {
	store := pool(t)
	writeStore(t, store, `{"claude":{"type":"o_auth","access":"a","refresh":"r","expires_at":0,"account_id":null}}`)
	first := snap(t, store).Accounts("claude")
	if len(first) != 1 || !strings.HasPrefix(first[0].ID, "account-") || first[0].Health != (Health{}) {
		t.Fatal(first)
	}
	// The identity is stable across reads, before a write upgrades the file.
	if again := snap(t, store).Accounts("claude"); again[0].ID != first[0].ID {
		t.Fatal(again)
	}
	must(t, store.Select("claude", first[0].ID))
	data, err := os.ReadFile(store.Path)
	must(t, err)
	for _, want := range []string{`"version":2`, `"selected":{"claude":"` + first[0].ID + `"}`} {
		if !strings.Contains(string(data), want) {
			t.Error(string(data))
		}
	}
}

func TestAccountStoreFromANewerWriterLoads(t *testing.T) {
	store := pool(t)
	reset := Now() + 60
	writeStore(t, store, `{"version":2,"future_top_level":true,"accounts":{"claude":[{"id":"account-0000000000000001",
		"label":"work","credential":{"type":"api_key","key":"fixture"},"last_used_at":0,"future_account_field":1,
		"health":{"state":"ok","remaining_percent":40,"reset_at":`+strconv.FormatUint(reset, 10)+`,"future_health_field":"x"}}]},
		"selected":{"claude":"account-0000000000000001"}}`)
	accounts := snap(t, store).Accounts("claude")
	if len(accounts) != 1 || accounts[0].Health.ResetAt != reset {
		t.Error(accounts)
	}
}

func TestAccountFilesAreOwnerOnlyAndVersioned(t *testing.T) {
	store := pool(t)
	addLogins(t, store, "codex", "a")
	info, err := os.Stat(store.Path)
	must(t, err)
	if info.Mode().Perm()&0o077 != 0 {
		t.Error(info.Mode())
	}
	must(t, os.Chmod(store.Path, 0o644))
	if _, err := store.Snapshot(); err == nil {
		t.Error("a public file loaded")
	}
	writeStore(t, store, `{"version":99,"accounts":{},"selected":{}}`)
	if _, err := store.Snapshot(); err == nil {
		t.Error("an unknown version loaded")
	}
}

func TestAccountSelectionRemovalAndHealth(t *testing.T) {
	store := pool(t)
	label := "primary"
	first, err := store.AddAccount("openai-api", NewAPIKey("key-one"), &label)
	must(t, err)
	second, err := store.AddAccount("openai-api", NewAPIKey("key-two"), nil)
	must(t, err, store.Select("openai-api", second.ID))
	if first.ID == second.ID || snap(t, store).SelectedID("openai-api") != second.ID || activeID(t, store, "openai-api", Now()) != second.ID {
		t.Fatal("selection")
	}
	zero := uint8(0)
	must(t, store.SetHealth("openai-api", second.ID, QuotaHealth("quota exhausted", Now(), &zero)))
	if activeID(t, store, "openai-api", Now()) != first.ID {
		t.Error("an exhausted selection did not fall back")
	}
	text := ""
	for _, info := range snap(t, store).Infos("openai-api") {
		data, err := info.State.MarshalText()
		must(t, err)
		text += string(data) + " " + deref(info.Label) + " "
	}
	if !strings.Contains(text, "quota") || strings.Contains(text, "key-") {
		t.Error(text)
	}
	removed, err := store.RemoveAccount("openai-api", first.ID)
	must(t, err)
	if !removed || len(snap(t, store).Accounts("openai-api")) != 1 {
		t.Error("remove")
	}
	_, err = store.RemoveAccount("openai-api", second.ID)
	must(t, err)
	if s := snap(t, store); s.SelectedID("openai-api") != "" || len(s.Accounts("openai-api")) != 0 {
		t.Error("the selection stayed")
	}
	if store.SetHealth("openai-api", "account-missing", OKHealth(Now())) == nil || store.Select("openai-api", "account-missing") == nil {
		t.Error("a missing account was accepted")
	}
}

func deref(text *string) string {
	if text == nil {
		return ""
	}
	return *text
}

func TestAccountPoolIsBounded(t *testing.T) {
	store := pool(t)
	for i := range MaxAccounts {
		addLogins(t, store, "claude", strconv.Itoa(i))
	}
	if _, err := store.AddAccount("claude", login("extra"), nil); err == nil {
		t.Error("a ninth account")
	}
	must(t, store.Put("claude", login("replaced")))
	accounts := snap(t, store).Accounts("claude")
	if len(accounts) != MaxAccounts || accounts[0].Credential.token() != "replaced" {
		t.Error("the put did not replace one slot")
	}
	for _, label := range []string{"  ", strings.Repeat("x", 200)} {
		if _, err := pool(t).AddAccount("claude", login("bad"), &label); err == nil {
			t.Error("label", label)
		}
	}
}

func TestStaleRefreshWriteKeepsTheNewerCredential(t *testing.T) {
	store := pool(t)
	id := addLogins(t, store, "claude", "access")[0]
	stale := snap(t, store).Accounts("claude")[0].Credential.Identity()
	winner := login("access-new")
	for _, update := range []Credential{winner, login("access-late")} {
		applied, err := store.ReplaceRefreshed("claude", id, stale, update)
		if err != nil || applied.Identity() != winner.Identity() {
			t.Error(applied.token(), err)
		}
	}
	if _, err := store.ReplaceRefreshed("claude", "account-missing", stale, winner); err == nil {
		t.Error("a missing account was accepted")
	}
}

func TestQuotaDecidesTheActiveAccount(t *testing.T) {
	store := pool(t)
	ids := addLogins(t, store, "claude", "one", "two", "three")
	at := Now()
	remaining := func(i int, percent uint8, when uint64) {
		must(t, store.RecordRemaining("claude", ids[i], percent, 0, when))
	}
	five := func(i int, percent uint8) { must(t, store.RecordFiveHour("claude", ids[i], percent, at)) }
	active := func(step string, want int, when uint64) {
		t.Helper()
		if got := activeID(t, store, "claude", when); got != ids[want] {
			t.Error(step, slices.Index(ids, got))
		}
	}
	must(t, store.Select("claude", ids[0]))
	active("unknown quota keeps the selection", 0, at)
	remaining(0, 5, at)
	remaining(1, 30, at)
	remaining(2, 70, at)
	active("the sibling with most quota", 2, at)
	active("old observations are ignored", 0, at+3600)
	remaining(1, 4, at)
	remaining(2, 3, at)
	active("no healthier sibling", 0, at)

	// The 5h window decides even when the longer window is healthy.
	remaining(0, 40, at)
	remaining(1, 60, at)
	remaining(2, 2, at)
	five(0, 3)
	five(1, 60)
	active("5h window nearly empty", 1, at)
	five(0, 6)
	active("above the threshold", 0, at)
	five(0, 1)
	remaining(0, 80, at+3600)
	active("stale 5h reading", 0, at+3600)

	// A full 5h window does not hide a nearly empty longer window.
	five(0, 100)
	remaining(0, 3, at)
	active("long window nearly empty", 1, at)
	if snap(t, store).SelectedID("claude") != ids[0] {
		t.Error("the stored selection changed")
	}
}

func TestExhaustedWindowsBlockUntilReset(t *testing.T) {
	store := pool(t)
	ids := addLogins(t, store, "codex", "a", "b")
	other := addLogins(t, store, "claude", "c")[0]
	at := Now()
	reset := at + 7*24*3600
	must(t, store.Select("codex", ids[0]), store.RecordFiveHour("codex", ids[0], 100, at),
		store.RecordRemaining("codex", ids[0], 0, reset, at), store.RecordRemaining("codex", "missing", 0, 0, at))
	for _, when := range []uint64{at, at + 901, at + 3600} {
		if _, ok := snap(t, store).NextUsable("codex", ids[1], when); ok || activeID(t, store, "codex", when) != ids[1] {
			t.Error("the empty account is usable", when-at)
		}
	}
	must(t, store.RecordRemaining("codex", ids[1], 0, reset, at))
	for _, when := range []uint64{at, at + 901, at + 3600} {
		if activeID(t, store, "codex", when) != "" || snap(t, store).HasQuota("codex", when) {
			t.Error("an empty pool is usable", when-at)
		}
	}
	if activeID(t, store, "codex", reset+1) != ids[0] || activeID(t, store, "claude", at) != other {
		t.Error("reset or provider separation")
	}
}

func TestQuotaResetTimes(t *testing.T) {
	store := pool(t)
	id := addLogins(t, store, "codex", "a")[0]
	at := Now()
	has := func(when uint64) bool { return snap(t, store).HasQuota("codex", when) }
	must(t, store.RecordRemaining("codex", id, 0, at+3600, at))
	if has(at) || has(at+901) {
		t.Error("the cooldown ended the block")
	}
	// A rejection keeps the known reset.
	must(t, store.MarkQuota("codex", id, at+901))
	if has(at+1802) || !has(at+3601) || !snap(t, store).HasQuota("claude", at) {
		t.Error("rejection or reset")
	}
	// A fresh positive report opens the route again.
	must(t, store.RecordRemaining("codex", id, 0, at+7200, at+3700), store.RecordRemaining("codex", id, 40, 0, at+3760))
	if !has(at + 3760) {
		t.Error("recovery")
	}
	must(t, store.RecordRemaining("codex", id, 0, ^uint64(0), at+4000))
	if snap(t, store).Accounts("codex")[0].Health.ResetAt != 0 || !has(at+4901) {
		t.Error("an absurd reset parked the route")
	}
}

func TestCodexEmailLabelAndLastUse(t *testing.T) {
	store := pool(t)
	claims := base64.RawURLEncoding.EncodeToString([]byte(`{"https://api.openai.com/profile":{"email":"me@example.test"}}`))
	id := addLogins(t, store, "codex", "h."+claims+".s")[0]
	info := func() AccountInfo { return snap(t, store).Infos("codex")[0] }
	if got := info(); deref(got.Label) != "me@example.test" || got.LastUsedAt != 0 {
		t.Error(deref(got.Label), got.LastUsedAt)
	}
	must(t, store.LabelIfEmpty("codex", id, "Work"), store.LabelIfEmpty("codex", id, "Other"))
	if deref(info().Label) != "Work" {
		t.Error(deref(info().Label))
	}
	for _, step := range [][2]uint64{{1000, 1000}, {1030, 1000}, {1100, 1100}} {
		must(t, store.Touch("codex", id, step[0]))
		if got := info().LastUsedAt; got != step[1] {
			t.Error(step, got)
		}
	}
}

// claudeRoute rejects the first request for quota and answers the others.
func claudeRoute(t *testing.T, store CredentialStore, tokens *[]string) *SubscriptionProvider {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		*tokens = append(*tokens, strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer "))
		if len(*tokens) == 1 {
			w.WriteHeader(429)
			if _, err := io.WriteString(w, `{"error":{"code":"insufficient_quota","message":"quota"}}`); err != nil {
				t.Error(err)
			}
			return
		}
		if _, err := io.WriteString(w, "data: {\"type\":\"message_stop\"}\n\n"); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(server.Close)
	provider, err := NewSubscriptionProvider(Claude, "test", store, server.URL+"/v1/messages")
	must(t, err)
	return provider
}

func TestRotationStaysOnTheRouteAndIsOptIn(t *testing.T) {
	for _, rotation := range []bool{true, false} {
		store, tokens := pool(t), []string{}
		ids := addLogins(t, store, "claude", "token-one", "token-two")
		addLogins(t, store, "codex", "other-token")
		provider := claudeRoute(t, store, &tokens)
		provider.Rotation = rotation
		_, err := provider.Stream(context.Background(), ask(), make(chan Event, 32))
		accounts := snap(t, store).Accounts("claude")
		if rotation {
			if err != nil || !slices.Equal(tokens, []string{"token-one", "token-two"}) ||
				accounts[0].Health.State != HealthQuota || accounts[1].Health.State != HealthOK ||
				activeID(t, store, "claude", Now()) != ids[1] {
				t.Error(tokens, err, accounts)
			}
		} else if !errors.Is(err, ErrQuota) || len(tokens) != 1 ||
			accounts[0].Health.State != HealthOK || accounts[1].Health.State != HealthOK {
			t.Error(tokens, err, accounts)
		}
	}
}

func TestSubscriptionPoolWithoutAUsableAccountSendsNothing(t *testing.T) {
	store, tokens := pool(t), []string{}
	id := addLogins(t, store, "claude", "token-one")[0]
	provider := claudeRoute(t, store, &tokens)
	provider.Rotation = true
	at := Now()
	must(t, store.RecordRemaining("claude", id, 0, at+3600, at))
	if _, err := provider.Stream(context.Background(), ask(), make(chan Event, 16)); !errors.Is(err, ErrQuota) {
		t.Error(err)
	}
	_, err := store.RemoveAccount("claude", id)
	must(t, err)
	_, err = provider.Stream(context.Background(), ask(), make(chan Event, 16))
	if err == nil || strings.Contains(err.Error(), "token-one") || len(tokens) != 0 {
		t.Error(err, tokens)
	}
}

func TestSubscriptionModelsReportCatalogLimits(t *testing.T) {
	provider, err := NewSubscriptionProvider(Codex, "gpt-6.1-sol", pool(t), "")
	must(t, err)
	limits, ok := ModelLimits(Codex, "gpt-6.1-sol")
	info := provider.Model()
	if !ok || info.ContextTokens != limits.ContextTokens || info.OutputTokens != limits.OutputTokens {
		t.Error(info, limits, ok)
	}
}
