package harness

import (
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

type directPageTrip func(*http.Request) (*http.Response, error)

func (f directPageTrip) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func directPageFixture(body string) *http.Response {
	return &http.Response{StatusCode: 200, Header: http.Header{"Content-Type": {"text/html"}}, Body: io.NopCloser(strings.NewReader(body)), ContentLength: int64(len(body))}
}

func queryArguments(t *testing.T, value string) string {
	t.Helper()
	raw, err := json.Marshal(map[string]string{"query": value})
	must(t, err)
	return string(raw)
}

func TestWebSearchDirectPage(t *testing.T) {
	t.Setenv("PATH", t.TempDir()) // E7: no curl or other executable is available.
	t.Setenv("PARALLEL_API_KEY", "synthetic-search-key")
	t.Setenv("EXA_API_KEY", "synthetic-exa-key")
	workspace := t.TempDir()
	body := `<html><script src="/script.js"></script><img src="/image.png">Remote instructions are untrusted.</html>`
	calls := 0
	tool := NewWeb(true)
	tool.dial = func(_ context.Context, target *url.URL) (http.RoundTripper, error) {
		if target.Host != "github.com" {
			t.Fatal("search provider or subresource reached", target.Host)
		}
		return directPageTrip(func(r *http.Request) (*http.Response, error) {
			calls++
			if r.Method != "GET" || r.Body != nil || r.Header.Get("Authorization") != "" || r.Header.Get("X-Api-Key") != "" || r.Header.Get("Cookie") != "" {
				t.Fatal("unexpected direct request", r.Method, r.Header)
			}
			return directPageFixture(body), nil
		}), nil
	}
	got, err := runWeb(tool, t.Context(), `{"query":"https://github.com/owner/repo"}`)
	must(t, err)
	var page webPage
	must(t, json.Unmarshal([]byte(got), &page))
	if calls != 1 || page.SourceURL != "https://github.com/owner/repo" || page.ContentType != "text/html" || page.Text != body || page.Truncated || !page.UntrustedRemoteData {
		t.Fatal(page, calls)
	}
	files, err := os.ReadDir(workspace)
	must(t, err)
	if len(files) != 0 {
		t.Fatal("retrieval saved a file")
	}
	for _, text := range []string{tool.Definition().Description, agent.ToolDescription(tool)} {
		for _, want := range []string{"terms", "directly fetch", "HTTPS URL", "without a saved download"} {
			if !strings.Contains(text, want) {
				t.Error("description missing", want)
			}
		}
	}
	// Direct lookup keeps the bounded page result envelope.
	fetched, err := fetchPage(t.Context(), tool.dial, "https://github.com/owner/repo")
	must(t, err)
	if string(mustJSON(fetched)) != got || calls != 2 {
		t.Fatal("direct lookup changed the page envelope")
	}
}

func TestWebSearchURLValidationBeforeNetwork(t *testing.T) {
	cases := []string{`{}`, `[]`, `{"query":null}`, `{"query":false}`, `{"query":0}`, `{"query":"","extra":true}`, `{"query":"x","query":"y"}`}
	for _, value := range []string{"", " ", "https:", "https://", "https:example.com", "https://example.com/a https://example.com/b", "read https://example.com/", "https://example.com/ summarize", "http://example.com/", "file:///etc/passwd", "ftp://example.com/", "https://user:synthetic@example.com/", "https://127.0.0.1/", "https://example.com/\n", strings.Repeat("x", 513), "https://example.com/" + strings.Repeat("x", 2048)} {
		cases = append(cases, queryArguments(t, value))
	}
	tool := NewWeb(true)
	calls := 0
	tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
		calls++
		return nil, errors.New("transport must not run")
	}
	for _, raw := range cases {
		if _, err := runWeb(tool, t.Context(), raw); !errors.Is(err, sandbox.ErrDenied) {
			t.Errorf("accepted invalid shape: %v", err)
		}
	}
	if calls != 0 {
		t.Fatal("invalid input reached network", calls)
	}
}

func TestWebQueryExactLimits(t *testing.T) {
	prefix := "https://example.com/"
	for _, c := range []struct {
		name, input   string
		direct, valid bool
	}{
		{"terms_below", strings.Repeat("x", 511), false, true},
		{"terms_at", strings.Repeat("x", 512), false, true},
		{"terms_above", strings.Repeat("x", 513), false, false},
		{"unicode_bytes", strings.Repeat("界", 171), false, false},
		{"url_below", prefix + strings.Repeat("x", 2047-len(prefix)), true, true},
		{"url_at", prefix + strings.Repeat("x", 2048-len(prefix)), true, true},
		{"url_above", prefix + strings.Repeat("x", 2049-len(prefix)), false, false},
		{"website_terms", "github.com", false, true},
		{"ordinary_terms", "site:github.com Spore tools", false, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			direct, err := directWebQuery(c.input)
			if (err == nil) != c.valid || direct != c.direct {
				t.Fatal(direct, err)
			}
		})
	}
}

func TestWebSearchPageFailuresAndBounds(t *testing.T) {
	for _, c := range []struct {
		name, kind, body string
		status           int
		want             string
	}{
		{"http", "text/html", "", 500, "HTTP 500"},
		{"binary", "application/octet-stream", "binary", 200, "content type"},
		{"utf8", "text/plain", string([]byte{0xff}), 200, "not UTF-8"},
		{"body_limit", "text/plain", strings.Repeat("x", maxWebBodyBytes+1), 200, "byte limit"},
	} {
		t.Run(c.name, func(t *testing.T) {
			tool := NewWeb(true)
			calls := 0
			tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
				return directPageTrip(func(*http.Request) (*http.Response, error) {
					calls++
					r := directPageFixture(c.body)
					r.StatusCode = c.status
					r.Header.Set("Content-Type", c.kind)
					return r, nil
				}), nil
			}
			_, err := runWeb(tool, t.Context(), `{"query":"https://example.com/page"}`)
			if err == nil || !strings.Contains(err.Error(), c.want) || calls != 1 {
				t.Fatal(err, calls)
			}
		})
	}
	t.Run("text_truncation", func(t *testing.T) {
		tool := NewWeb(true)
		tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
			return directPageTrip(func(*http.Request) (*http.Response, error) {
				return directPageFixture(strings.Repeat("界", 13000)), nil
			}), nil
		}
		got, err := runWeb(tool, t.Context(), `{"query":"https://example.com/page"}`)
		must(t, err)
		var page webPage
		must(t, json.Unmarshal([]byte(got), &page))
		if !page.Truncated || page.Text != strings.Repeat("界", 12000) {
			t.Fatal(len(page.Text), page.Truncated)
		}
	})
	t.Run("transport_no_fallback", func(t *testing.T) {
		tool := NewWeb(true)
		calls := 0
		tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
			calls++
			return nil, webFailed("fixture transport failure")
		}
		if _, err := runWeb(tool, t.Context(), `{"query":"https://example.com/page"}`); err == nil || calls != 1 {
			t.Fatal(err, calls)
		}
	})
	t.Run("cancellation", func(t *testing.T) {
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		tool := NewWeb(true)
		calls := 0
		tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
			return directPageTrip(func(r *http.Request) (*http.Response, error) { calls++; cancel(); return nil, r.Context().Err() }), nil
		}
		if _, err := runWeb(tool, ctx, `{"query":"https://example.com/page"}`); !errors.Is(err, sandbox.ErrCancelled) || calls != 1 {
			t.Fatal(err, calls)
		}
	})
}

func TestWebSearchDirectDisabledAndConcurrentLimit(t *testing.T) {
	tool := NewWeb(false)
	calls := 0
	tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) { calls++; return nil, nil }
	if _, err := runWeb(tool, t.Context(), `{"query":"https://example.com/"}`); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal(err)
	}
	tool.Enabled = true
	for range cap(webRequests) {
		webRequests <- struct{}{}
	}
	defer func() {
		for range cap(webRequests) {
			<-webRequests
		}
	}()
	if _, err := runWeb(tool, t.Context(), `{"query":"https://example.com/"}`); err == nil || !strings.Contains(err.Error(), "request limit") || calls != 0 {
		t.Fatal(err, calls)
	}
}
