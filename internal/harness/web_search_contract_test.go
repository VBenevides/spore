package harness

import (
	"context"
	"encoding/json/jsontext"
	"net/http"
	"slices"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestHostedSearchRequestsAndCredentials(t *testing.T) {
	exa, parallel := exaSearch.arguments("rust"), parallelSearch.arguments("rust")
	if exa["query"] != "rust" || exa["objective"] != "rust" || parallel["objective"] != "rust" ||
		!slices.Equal(parallel["search_queries"].([]string), []string{"rust"}) {
		t.Error(exa, parallel)
	}
	for _, endpoint := range []string{parallelSearch.endpoint, exaSearch.endpoint} {
		if _, err := admitURL(endpoint); err != nil {
			t.Error(endpoint, err)
		}
	}
	secret := models.NewSecret("fixture-secret")
	first, err := parallelSearch.authorization(&secret)
	if err != nil || first.Get("Authorization") != "Bearer fixture-secret" || len(first) != 1 {
		t.Error("parallel", err)
	}
	second, err := exaSearch.authorization(&secret)
	if err != nil || second.Get("X-Api-Key") != "fixture-secret" || len(second) != 1 {
		t.Error("exa", err)
	}
	long := models.NewSecret(strings.Repeat("x", 5_000))
	if _, err := parallelSearch.authorization(&long); err == nil ||
		!strings.Contains(err.Error(), "too long") || strings.Contains(err.Error(), "xxxx") {
		t.Error(err)
	}
	for _, value := range []string{"", " ", "\t", "\n", " \t\r\n "} {
		t.Setenv("PARALLEL_API_KEY", value)
		if key, err := searchKey("PARALLEL_API_KEY", "Parallel"); err != nil || key != nil {
			t.Error("an empty value is a key", err)
		}
	}
	t.Setenv("PARALLEL_API_KEY", " fixture-secret\n")
	if _, err := searchKey("PARALLEL_API_KEY", "Parallel"); err == nil ||
		!strings.Contains(err.Error(), "Parallel search credential is invalid") || strings.Contains(err.Error(), "fixture-secret") {
		t.Error(err)
	}
}

func TestSearchProviderOrder(t *testing.T) {
	t.Setenv("PARALLEL_API_KEY", "")
	t.Setenv("EXA_API_KEY", "")
	var hosts []string
	tool := NewWeb(true)
	tool.dial = localDialer(t, func(w http.ResponseWriter, r *http.Request) {
		hosts = append(hosts, r.Host)
		w.WriteHeader(500)
	})
	_, err := runWeb(tool, context.Background(), `{"query":"q"}`)
	if err == nil {
		t.Fatal("no failure")
	}
	last := -1
	for _, label := range []string{"Parallel hosted MCP:", "provider-native search:", "Exa hosted MCP:", "English Wikipedia:"} {
		at := strings.Index(err.Error(), label)
		if at <= last {
			t.Fatal("order", err)
		}
		last = at
	}
	if !slices.Equal(hosts, []string{"search.parallel.ai", "mcp.exa.ai", "en.wikipedia.org"}) {
		t.Error(hosts)
	}
}

func TestHostedSearchRefusesPagesAndRedirects(t *testing.T) {
	transport := func(handler http.HandlerFunc) http.RoundTripper {
		target, err := admitURL("https://example.com/mcp")
		if err != nil {
			t.Fatal(err)
		}
		got, err := localDialer(t, handler)(context.Background(), target)
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	post := func(trip http.RoundTripper) error {
		headers := http.Header{"Authorization": {"Bearer fixture-secret"}}
		_, err := postMCP(context.Background(), trip, "https://example.com/mcp", map[string]any{"id": 1, "method": "initialize"},
			headers, "", "", true, "fixture")
		return err
	}
	err := post(transport(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Accept") != "application/json, text/event-stream" || r.Header.Get("Mcp-Session-Id") != "" {
			t.Error(r.Header)
		}
		w.Header().Set("Content-Type", "text/html")
		testutil.Write(t, w, "<html></html>")
	}))
	if err == nil || terminalWebError(err) || !strings.Contains(err.Error(), "unsupported remote content type") {
		t.Error(err)
	}
	calls := 0
	err = post(transport(func(w http.ResponseWriter, r *http.Request) {
		calls++
		w.Header().Set("Location", "https://redirect-target.invalid/leak")
		w.WriteHeader(302)
		testutil.Write(t, w, "redirect body fixture-secret")
	}))
	if err == nil || calls != 1 || !strings.Contains(err.Error(), "HTTP 302") {
		t.Fatal(calls, err)
	}
	for _, private := range []string{"fixture-secret", "redirect-target", "redirect body"} {
		if strings.Contains(err.Error(), private) {
			t.Error(private, err)
		}
	}
}

func TestHostedResultBoundsAndFraming(t *testing.T) {
	for _, test := range []struct{ contentType, body, want string }{
		{"application/json; charset=utf-8", `{"jsonrpc":"2.0","id":2,"result":{"a":"ok"}}`, `{"a":"ok"}`},
		{"text/event-stream", "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"a\":1}}\r\n\r\n", `{"a":1}`},
	} {
		got, err := parseMCPResponse(test.contentType, test.body, 2, "fixture")
		if err != nil || string(got) != test.want {
			t.Error(string(got), err)
		}
	}
	if _, err := parseMCPResponse("application/json", `{"jsonrpc":"2.0.0","id":2,"result":{}}`, 2, "fixture"); err == nil {
		t.Error("accepted 2.0.0")
	}
	got, err := parallelSearch.normalize(jsontext.Value(`{"content":[{"type":"text","text":"`+strings.Repeat("summary ", 2_000)+
		`"}],"structuredContent":{"results":[{"title":"Rust","url":"https://rust-lang.org/","excerpt":"language"},`+
		`{"title":"unsafe","url":"javascript:alert(1)","text":"never a link"}]}}`), nil)
	if err != nil {
		t.Fatal(err)
	}
	entries := got["results"].([]searchEntry)
	if got["truncated"] != true || got["untrusted_remote_data"] != true || got["source_url"] != parallelSearch.endpoint ||
		utf8.RuneCountInString(got["text"].(string)) > maxWebText || entries[0].SourceURL != "https://rust-lang.org/" ||
		entries[1].SourceURL != parallelSearch.endpoint {
		t.Error(got["truncated"], entries)
	}
}
