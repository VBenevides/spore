package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestAdmitURL(t *testing.T) {
	for _, input := range []string{
		"http://example.com", "https://user:secret@example.com", "https://example.com:8443",
		"file:///etc/passwd", "https://127.0.0.1", "https://[::1]", "https://169.254.169.254/latest",
		"https://192.168.1.1", "https://100.64.0.1", "https://localhost", "https://0x7f000001",
		"https://[::ffff:127.0.0.1]", "https://127.1", "https://2130706433", "https://0x7f.0.0.0x1",
		"https://a.localhost./", "https://intranet", "https://example.com\\@127.0.0.1/", "https://[fe80::1%25eth0]/",
		"https:example.com", "https://example.com/\n", "https://" + strings.Repeat("a", 2048) + ".com",
	} {
		if u, err := admitURL(input); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(input, u, err)
		}
	}
	for input, want := range map[string]string{
		"HTTPS://Example.COM:443/path#fragment": "https://example.com/path",
		" https://example.com":                  "https://example.com/",
		"https://8.8.8.8/":                      "https://8.8.8.8/",
		"https://[2606:4700:4700::1111]/":       "https://[2606:4700:4700::1111]/",
		"https://bücher.example/":               "https://xn--bcher-kva.example/",
	} {
		if u, err := admitURL(input); err != nil || u.String() != want {
			t.Fatal(input, u, err)
		}
	}
}

func TestResolvePublicRefusesMixedAnswers(t *testing.T) {
	lookup := func(addresses ...string) func(context.Context, string, string) ([]netip.Addr, error) {
		return func(context.Context, string, string) (out []netip.Addr, _ error) {
			for _, address := range addresses {
				out = append(out, netip.MustParseAddr(address))
			}
			return out, nil
		}
	}
	ctx := context.Background()
	if got, err := resolvePublic(ctx, "a.example", lookup("::ffff:8.8.8.8")); err != nil || got[0].String() != "8.8.8.8" {
		t.Fatal(got, err)
	}
	for _, addresses := range [][]string{{}, {"8.8.8.8", "10.0.0.1"}, {"::ffff:127.0.0.1"}, {"fd00::1"}, {"2002:7f00:1::"}} {
		if _, err := resolvePublic(ctx, "a.example", lookup(addresses...)); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(addresses, err)
		}
	}
}

// localDialer sends every admitted URL to a local TLS server.
func localDialer(t *testing.T, handler http.HandlerFunc) webDialer {
	t.Helper()
	server := httptest.NewTLSServer(handler)
	t.Cleanup(server.Close)
	transport := server.Client().Transport.(*http.Transport).Clone()
	transport.DisableCompression = true
	transport.TLSClientConfig.ServerName = "example.com" // the test certificate
	transport.DialContext = func(ctx context.Context, network, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, network, server.Listener.Addr().String())
	}
	return func(context.Context, *url.URL) (http.RoundTripper, error) { return transport, nil }
}

func runWeb(tool *Web, ctx context.Context, arguments string) (string, error) {
	return tool.Execute(ctx, jsontext.Value(arguments), nil)
}

func TestWebSearchDirectHTTPS(t *testing.T) {
	tool := NewWeb(true)
	tool.dial = localDialer(t, func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/start":
			http.Redirect(w, r, "/end", http.StatusFound)
		case "/private":
			http.Redirect(w, r, "https://127.0.0.1/secret", http.StatusFound)
		case "/loop":
			http.Redirect(w, r, "/loop", http.StatusFound)
		case "/binary":
			w.Header().Set("Content-Type", "application/octet-stream")
		case "/large":
			w.Header().Set("Content-Type", "text/plain")
			// Discarded on purpose: the client stops at the byte limit and can
			// close the connection before the write ends.
			_, _ = io.WriteString(w, strings.Repeat("x", maxWebBodyBytes+1))
		case "/latin":
			w.Header().Set("Content-Type", "text/plain")
			testutil.Write(t, w, []byte{0xff})
		case "/error":
			w.WriteHeader(500)
		default:
			w.Header().Set("Content-Type", "text/html")
			testutil.Write(t, w, strings.Repeat("λ", 13_000))
		}
	})
	ctx := context.Background()
	got, err := runWeb(tool, ctx, `{"query":"https://example.com/start"}`)
	want := `{"content_type":"text/html","source_url":"https://example.com/end","text":"` + strings.Repeat("λ", 12_000) +
		`","truncated":true,"untrusted_remote_data":true}`
	if err != nil || got != want {
		t.Fatal(len(got), err)
	}
	for path, part := range map[string]string{
		"/private": "private or reserved", "/loop": "redirect limit", "/binary": "content type",
		"/large": "byte limit", "/latin": "not UTF-8", "/error": "HTTP 500",
	} {
		_, err := runWeb(tool, ctx, `{"query":"https://example.com`+path+`"}`)
		refused(t, err, part)
	}
	for _, arguments := range []string{`{}`, `{"query":"a","x":1}`, `{"query":1}`, `{"query":" "}`, `[]`, `{"url":"https://example.com/"}`} {
		if _, err := runWeb(tool, ctx, arguments); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(arguments, err)
		}
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := runWeb(tool, cancelled, `{"query":"https://example.com/"}`); err != sandbox.ErrCancelled {
		t.Fatal(err)
	}
	disabled := NewWeb(false)
	_, err = runWeb(disabled, ctx, `{"query":"https://example.com/"}`)
	refused(t, err, "disabled")
}

func TestSearchChain(t *testing.T) {
	calls := 0
	provider := func(label string, err error) searchProvider {
		return searchProvider{label, func(context.Context) (map[string]any, error) {
			calls++
			return map[string]any{"provider": label}, err
		}}
	}
	ctx := context.Background()
	got, err := runSearchChain(ctx, []searchProvider{provider("first", webFailed("one")), provider("second", nil), provider("third", nil)})
	if err != nil || calls != 2 || got["provider"] != "second" || got["attempts"].([]searchAttempt)[0].Provider != "first" {
		t.Fatal(got, err)
	}
	calls = 0
	_, err = runSearchChain(ctx, []searchProvider{provider("first", webFailed("one")), provider("second", questionDenied("policy")), provider("third", nil)})
	if !errors.Is(err, sandbox.ErrDenied) || calls != 2 {
		t.Fatal(calls, err)
	}
	_, err = runSearchChain(ctx, []searchProvider{provider("first", webFailed("one")), provider("second", webFailed("two"))})
	refused(t, err, "first: execution failed: one; second:")
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	calls = 0
	if _, err := runSearchChain(cancelled, []searchProvider{provider("first", nil)}); err != sandbox.ErrCancelled || calls != 0 {
		t.Fatal(calls, err)
	}
}

func TestHostedSearchExchange(t *testing.T) {
	t.Setenv("PARALLEL_API_KEY", "fixture-secret")
	t.Setenv("EXA_API_KEY", " ")
	var seen []string
	tool := NewWeb(true)
	tool.dial = localDialer(t, func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		seen = append(seen, r.Method+" "+r.Header.Get("Authorization")+" "+r.Header.Get("Mcp-Session-Id")+" "+
			r.Header.Get("Mcp-Protocol-Version")+" "+string(body))
		switch {
		case r.Method == http.MethodDelete:
			w.WriteHeader(500)
		case strings.Contains(string(body), `"initialize"`):
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set("Mcp-Session-Id", "session")
			testutil.Write(t, w, `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}`)
		case strings.Contains(string(body), "tools/call"):
			w.Header().Set("Content-Type", "text/event-stream")
			testutil.Write(t, w, "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"found fixture-secret\"}]}}\r\n\r\n")
		default:
			w.WriteHeader(202)
		}
	})
	got, err := runWeb(tool, context.Background(), `{"query":"rust"}`)
	want := `{"attempts":[],"provider":"Parallel hosted MCP","results":[{"snippet":"found [REDACTED]",` +
		`"source_url":"https://search.parallel.ai/mcp","title":"Parallel hosted MCP"}],"source_url":"https://search.parallel.ai/mcp",` +
		`"text":"found [REDACTED]","truncated":false,"untrusted_remote_data":true}`
	if err != nil || got != want {
		t.Fatal(got, err)
	}
	if len(seen) != 4 || !strings.HasPrefix(seen[0], "POST Bearer fixture-secret   {") ||
		!strings.HasPrefix(seen[1], "POST Bearer fixture-secret session 2025-03-26 {") ||
		!strings.Contains(seen[2], `"search_queries":["rust"]`) || seen[3] != "DELETE Bearer fixture-secret session 2025-03-26 " {
		t.Fatalf("%q", seen)
	}
	t.Setenv("EXA_API_KEY", " bad")
	_, err = runWeb(tool, context.Background(), `{"query":"rust"}`)
	refused(t, err, "Exa search credential is invalid")
}

func TestSearchFallsThroughToWikipedia(t *testing.T) {
	t.Setenv("PARALLEL_API_KEY", "")
	t.Setenv("EXA_API_KEY", "")
	tool := NewWeb(true)
	tool.dial = localDialer(t, func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet || r.URL.Query().Get("srsearch") != "a & b" {
			w.WriteHeader(500)
			return
		}
		w.Header().Set("Content-Type", "application/json; charset=utf-8")
		testutil.Write(t, w, `{"query":{"search":[{"title":"A b","snippet":"s"}]}}`)
	})
	got, err := runWeb(tool, context.Background(), `{"query":"a & b"}`)
	for _, part := range []string{`"provider":"English Wikipedia"`, `"source_url":"https://en.wikipedia.org/wiki/A%20b"`,
		`"error":"Parallel hosted MCP: execution failed: Parallel hosted MCP returned HTTP 500"`,
		`"error":"provider-native search is unavailable`, `"provider":"Exa hosted MCP"`} {
		if err != nil || !strings.Contains(got, part) {
			t.Fatal(part, got, err)
		}
	}
}

func TestHostedResultParsing(t *testing.T) {
	for _, body := range []string{
		`{"id":2,"result":{}}`, `{"jsonrpc":"1.0","id":2,"result":{}}`, `{"jsonrpc":2.0,"id":2,"result":{}}`,
		`{"jsonrpc":"2.0","id":2.0,"result":{}}`, `{"jsonrpc":"2.0","id":2}`, `nope`,
		`{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"secret"}}`,
	} {
		if _, err := parseMCPResponse("application/json", body, 2, "fixture"); err == nil || strings.Contains(err.Error(), "secret") {
			t.Fatal(body, err)
		}
	}
	_, err := parseMCPResponse("text/event-stream", strings.Repeat("data: 1\n\n", 65), 2, "fixture")
	refused(t, err, "too many SSE events")
	for flag, part := range map[string]string{`"false"`: "non-boolean", `null`: "non-boolean", `true`: "search error"} {
		_, err := exaSearch.normalize(jsontext.Value(`{"isError":`+flag+`,"content":[{"type":"text","text":"x"}]}`), nil)
		refused(t, err, part)
	}
	secret := models.NewSecret("fixture-secret")
	got, err := exaSearch.normalize(jsontext.Value(`{"isError":false,"structuredContent":{"results":[`+
		`{"title":"fixture-secret","url":"https://example.com/?key=fixture-secret","excerpt":"fixture-secret","text":""},`+
		`{"title":"bad","url":"javascript:alert(1)","text":["a","b"]}]}}`), &secret)
	rendered := string(mustJSON(got))
	if err != nil || strings.Contains(rendered, "fixture-secret") || strings.Contains(rendered, "javascript:alert(1)\",\"title") {
		t.Fatal(rendered, err)
	}
	entries := got["results"].([]searchEntry)
	if len(entries) != 2 || entries[0].SourceURL != exaSearch.endpoint || entries[1].SourceURL != exaSearch.endpoint {
		t.Fatalf("%+v", entries)
	}

	wiki, err := wikipediaResults(webPage{SourceURL: "s", Text: `{"query":{"search":[{"title":"Rust (language), 1/2?","snippet":"x"}]}}`})
	if err != nil || wiki["results"].([]searchEntry)[0].SourceURL != "https://en.wikipedia.org/wiki/Rust%20(language),%201%2F2%3F" {
		t.Fatal(wiki, err)
	}
	if _, err := wikipediaResults(webPage{Text: "{}"}); err == nil {
		t.Fatal("accepted an unknown envelope")
	}
}
