package models

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"regexp"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func netCase(t *testing.T, input []byte) any {
	var c struct {
		Fn     string         `json:"fn"`
		Kind   string         `json:"kind"`
		Path   string         `json:"path"`
		Body   string         `json:"body"`
		Source int            `json:"source"`
		Wire   Wire           `json:"wire"`
		Reply  jsontext.Value `json:"reply"`
		Usage  bool           `json:"usage"`
		Chunks []string       `json:"chunks"`
	}
	if err := json.Unmarshal(input, &c); err != nil {
		t.Fatal(err)
	}
	result := func(value any, err error) any {
		if err != nil {
			return map[string]any{"err": err.Error()}
		}
		return map[string]any{"ok": value}
	}
	switch c.Fn {
	case "remote":
		return result(ParseCatalog(CatalogSources[c.Source], []byte(c.Body)))
	case "models":
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			if _, err := io.WriteString(w, c.Body); err != nil {
				t.Error(err)
			}
		}))
		defer server.Close()
		kind, _ := ParseKind(c.Kind)
		return result(FetchModels(context.Background(), kind, NewSecret("t"), server.URL+c.Path))
	case "render":
		var reply Reply
		if err := json.Unmarshal(c.Reply, &reply); err != nil {
			t.Fatal(err)
		}
		stream := NewReplyStream(c.Wire, "i", "m", 7, c.Usage)
		out := []string{stream.Start()}
		for _, chunk := range c.Chunks {
			text, err := stream.Text(chunk)
			if err != nil {
				t.Fatal(err)
			}
			out = append(out, text)
		}
		text, err := stream.Finish(reply)
		if err != nil {
			text = err.Error()
		}
		return []any{RenderReply(c.Wire, reply, "m", "i", 7), append(out, text, stream.Error("bad"))}
	}
	t.Fatal(c.Fn)
	return nil
}

func TestNetworkModulesMatchRust(t *testing.T) {
	data, err := os.ReadFile("testdata/net.txt")
	if err != nil {
		t.Fatal(err)
	}
	lines := bytes.Split(bytes.TrimSuffix(data, []byte("\n")), []byte("\n"))
	failures := 0
	for i := 0; i+1 < len(lines) && failures < 6; i += 2 {
		got, err := protocol.Encode(netCase(t, lines[i]))
		if err != nil {
			t.Fatal(err)
		}
		if want := lines[i+1]; !bytes.Equal(got, want) {
			failures++
			at := 0
			for at < len(got) && at < len(want) && got[at] == want[at] {
				at++
			}
			from := max(at-100, 0)
			t.Errorf("case %d %.200s\n got %.260s\nwant %.260s", i/2, lines[i], got[from:], want[from:])
		}
	}
}

func rustStore(t *testing.T) (result struct {
	Store     string         `json:"store"`
	Migrated  string         `json:"migrated"`
	Summaries jsontext.Value `json:"summaries"`
}) {
	data, err := os.ReadFile("testdata/rust-store.json")
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, &result); err != nil {
		t.Fatal(err)
	}
	return result
}

var accountID = regexp.MustCompile(`account-[0-9a-f]{16}`)

// numbered replaces random account ids by their order of first use.
func numbered(text string) string {
	seen := map[string]string{}
	return accountID.ReplaceAllStringFunc(text, func(id string) string {
		if seen[id] == "" {
			seen[id] = "id" + strings.Repeat("+", len(seen))
		}
		return seen[id]
	})
}

func TestStoreMatchesRust(t *testing.T) {
	want := rustStore(t)
	dir := t.TempDir()
	store := CredentialStore{Path: dir + "/sub/credentials.json"}
	check := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	account := "acct"
	label := "main"
	first, err := store.AddAccount("codex", Credential{OAuth: &OAuthCredential{
		Access: NewSecret("a.eyJlbWFpbCI6InVAZXhhbXBsZS5jb20ifQ.s"), Refresh: NewSecret("r"), ExpiresAt: 9, AccountID: &account}}, &label)
	check(err)
	_, err = store.AddAccount("codex", NewAPIKey("k"), nil)
	check(err)
	check(store.Put("openai-api", NewAPIKey("sk")))
	check(store.Select("codex", first.ID))
	_, err = store.MoveAccount("codex", first.ID, 1)
	check(err)
	check(store.MarkQuota("codex", first.ID, 100))
	check(store.RecordFiveHour("codex", first.ID, 3, 100))
	snapshot, err := store.Snapshot()
	check(err)
	check(store.SetHealth("openai-api", snapshot.Accounts("openai-api")[0].ID, ErrorHealth("boom", 5)))
	written, err := os.ReadFile(store.Path)
	check(err)
	if numbered(string(written)) != numbered(want.Store) {
		t.Errorf("store\n got %s\nwant %s", written, want.Store)
	}
	info, err := os.Stat(store.Path)
	check(err)
	if info.Mode().Perm() != 0o600 {
		t.Error(info.Mode())
	}
	// Go reads the file that Rust wrote.
	check(os.WriteFile(dir+"/rust.json", []byte(want.Store), 0o600))
	rust, err := CredentialStore{Path: dir + "/rust.json"}.Snapshot()
	check(err)
	summaries, err := protocol.Encode(rust.Infos("codex"))
	check(err)
	expected, err := protocol.Canonical(want.Summaries)
	check(err)
	if !bytes.Equal(summaries, expected) {
		t.Errorf("summaries\n got %s\nwant %s", summaries, expected)
	}
	// Migration gives the same stable identities.
	check(os.WriteFile(dir+"/legacy.json", []byte(`{"codex":{"type":"api_key","key":"k"}}`), 0o600))
	migrated := CredentialStore{Path: dir + "/new.json", Legacy: dir + "/legacy.json"}
	_, err = migrated.Snapshot()
	check(err)
	got, err := os.ReadFile(migrated.Path)
	check(err)
	if string(got) != want.Migrated {
		t.Errorf("migrated\n got %s\nwant %s", got, want.Migrated)
	}
}

func TestStoreRejections(t *testing.T) {
	dir := t.TempDir()
	for name, content := range map[string]string{
		"invalid JSON":   `{"secret`,
		"invalid schema": `{"version":2,"accounts":{"codex":[{"id":"a","credential":{"type":"api_key","key":"k","extra":1}}]}}`,
		"not supported":  `{"version":3}`,
		"too large":      strings.Repeat(" ", maxStoreBytes+1),
	} {
		path := dir + "/" + strings.ReplaceAll(name, " ", "")
		must(t, os.WriteFile(path, []byte(content), 0o600))
		_, err := CredentialStore{Path: path}.Snapshot()
		if err == nil || !strings.Contains(err.Error(), name) || strings.Contains(err.Error(), "secret") {
			t.Errorf("%s: %v", name, err)
		}
	}
	open := dir + "/open"
	must(t, os.WriteFile(open, []byte(`{}`), 0o600))
	must(t, os.Chmod(open, 0o644))
	if _, err := (CredentialStore{Path: open}).Snapshot(); err == nil {
		t.Error("a readable credential file passed")
	}
	must(t, os.Symlink(open, dir+"/link"))
	if _, err := (CredentialStore{Path: dir + "/link"}).Snapshot(); err == nil {
		t.Error("a symbolic link passed")
	}
}

func TestAccountSelection(t *testing.T) {
	store := CredentialStore{Path: t.TempDir() + "/c.json"}
	var ids []string
	for i := range MaxAccounts {
		a, err := store.AddAccount("p", NewAPIKey(strings.Repeat("k", i+1)), nil)
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, a.ID)
	}
	if _, err := store.AddAccount("p", NewAPIKey("x"), nil); err == nil {
		t.Error("the pool limit passed")
	}
	active := func(at uint64) string {
		s, err := store.Snapshot()
		if err != nil {
			t.Fatal(err)
		}
		a, _ := s.Active("p", at)
		return a.ID
	}
	const at = 10_000
	must(t, store.MarkQuota("p", ids[0], at))
	if active(at) != ids[1] || active(at+QuotaCooldownSeconds) != ids[0] {
		t.Error("cooldown")
	}
	must(t, store.RecordFiveHour("p", ids[1], 3, at))
	must(t, store.RecordFiveHour("p", ids[2], 50, at))
	must(t, store.RecordFiveHour("p", ids[3], 80, at))
	// An unknown sibling counts as zero, so the best known one wins.
	if got := active(at); got != ids[3] {
		t.Error("nearly exhausted", got)
	}
	must(t, store.RecordRemaining("p", ids[0], 0, at+5000, at+1000))
	s, _ := store.Snapshot()
	if a, _ := s.Active("p", at+2000); a.ID == ids[0] {
		t.Error("an empty window did not block")
	}
	if next, ok := s.NextUsable("p", ids[7], at+6000); !ok || next.ID != ids[0] {
		t.Error("rotation", next.ID)
	}
	if removed, err := store.RemoveAccount("p", ids[0]); !removed || err != nil {
		t.Error(removed, err)
	}
	if err := store.Select("p", ids[0]); err == nil {
		t.Error("a removed account was selected")
	}
}

// E1 of GO-SEC-03: parallel writers do not corrupt the store.
func TestParallelWriters(t *testing.T) {
	store := CredentialStore{Path: t.TempDir() + "/c.json"}
	account, err := store.AddAccount("p", NewAPIKey("old"), nil)
	if err != nil {
		t.Fatal(err)
	}
	identity := account.Credential.Identity()
	results := make(chan string)
	for i := range 4 {
		go func() {
			for {
				got, err := store.ReplaceRefreshed("p", account.ID, identity, NewAPIKey(strings.Repeat("n", i+1)))
				if errors.Is(err, ErrStoreBusy) {
					continue
				}
				if err != nil {
					t.Error(err)
				}
				results <- got.token()
				return
			}
		}()
	}
	winner := <-results
	for range 3 {
		if other := <-results; other != winner {
			t.Error("two refresh writes won", winner, other)
		}
	}
}

func TestQuota(t *testing.T) {
	bodies := map[string]string{
		"/codex": `{"rate_limit":{"primary_window":{"used_percent":100,"limit_window_seconds":2592000,"reset_at":7},
			"secondary_window":{"used_percent":-5,"limit_window_seconds":30000}}}`,
		"/claude": `{"limits":[{"kind":"session","percent":25.4,"resets_at":"2026-01-02T03:04:05.123Z"},
			{"kind":"weekly_all","percent":-1},{"kind":"monthly","percent":150,"resets_at":"2026-02-30T00:00:00Z"}]}`,
		"/go":      `{"usage":{"rolling":{"status":"rate-limited"},"weekly":{"percent":10,"resetsAt":"1970-01-01T00:01:00Z"}}}`,
		"/cc":      `{"windowLimits":{"fiveHour":{"used":1,"cap":4,"resetAt":9000},"weekly":{"used":1,"cap":0}}}`,
		"/profile": `{"account":{"email_address":"a@b"}}`,
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch body, ok := bodies[r.URL.Path]; {
		case ok:
			if _, err := io.WriteString(w, body); err != nil {
				t.Error(err)
			}
		case r.URL.Path == "/big":
			if _, err := io.WriteString(w, strings.Repeat(" ", maxQuotaBytes+1)); err != nil {
				t.Error(err)
			}
		case r.URL.Path == "/bad":
			if _, err := io.WriteString(w, "secret"); err != nil {
				t.Error(err)
			}
		default:
			w.WriteHeader(503)
		}
	}))
	defer server.Close()
	client := QuotaClient{server.URL + "/codex", server.URL + "/claude", server.URL + "/go", server.URL + "/cc", server.URL + "/profile"}
	oauth := Credential{OAuth: &OAuthCredential{Access: NewSecret("t")}}
	for _, c := range []struct {
		kind       Kind
		credential Credential
		want       string
	}{
		{Codex, oauth, `{"five_hour":null,"monthly":{"remaining_percent":0,"resets_at":7},"weekly":{"remaining_percent":100,"resets_at":0}}`},
		{Claude, oauth, `{"five_hour":{"remaining_percent":75,"resets_at":1767323045},"monthly":{"remaining_percent":0,"resets_at":0},"weekly":null}`},
		{OpenCodeGo, NewAPIKey("k"), `{"five_hour":{"remaining_percent":0,"resets_at":0},"monthly":null,"weekly":{"remaining_percent":90,"resets_at":60}}`},
		{CommandCodeSub, NewAPIKey("k"), `{"five_hour":{"remaining_percent":75,"resets_at":9},"monthly":null,"weekly":null}`},
		{OpenAI, NewAPIKey("k"), `{"five_hour":null,"monthly":null,"weekly":null}`},
	} {
		quota, err := client.Fetch(context.Background(), c.kind, c.credential)
		got, _ := protocol.Encode(quota)
		if err != nil || string(got) != c.want {
			t.Errorf("%s: %s %v", c.kind, got, err)
		}
	}
	if email, ok := client.ProfileEmail(context.Background(), Claude, oauth); !ok || email != "a@b" {
		t.Error("profile", email)
	}
	for path, want := range map[string]error{"/big": ErrQuotaInvalid, "/bad": ErrQuotaInvalid, "/no": QuotaStatusError(503)} {
		client.codex = server.URL + path
		if _, err := client.Fetch(context.Background(), Codex, oauth); err != want {
			t.Error(path, err)
		}
	}
	client.codex = "http://127.0.0.1:1"
	if _, err := client.Fetch(context.Background(), Codex, oauth); err != ErrQuotaNetwork {
		t.Error(err)
	}
}

func TestCatalogRefresh(t *testing.T) {
	entry := `[{"type":"chat","id":"m1","provider":"openai","api":"openai-responses","name":"M","contextWindow":2000,"maxTokens":1024}]`
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/openai" {
			http.Redirect(w, r, "/openai", http.StatusFound)
			return
		}
		if r.Header.Get("If-None-Match") == `"v1"` {
			w.WriteHeader(http.StatusNotModified)
			return
		}
		w.Header().Set("ETag", `"v1"`)
		testutil.Write(t, w, entry)
	}))
	defer server.Close()
	source := CatalogSources[2]
	got, err := FetchCatalog(context.Background(), server.URL, source, "")
	if err != nil || got.ETag != `"v1"` || len(got.Models) != 1 {
		t.Fatal(got, err)
	}
	if got, err = FetchCatalog(context.Background(), server.URL, source, got.ETag); err != nil || !got.NotModified {
		t.Fatal(got, err)
	}
	// A plain HTTP redirect is not followed.
	if _, err = FetchCatalog(context.Background(), server.URL+"/x", source, ""); err == nil {
		t.Error("an insecure redirect was followed")
	}
}
