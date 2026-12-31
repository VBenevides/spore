package harness

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/netip"
	"net/url"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type countedWebBody struct {
	io.Reader
	closed *int
}

func (b countedWebBody) Close() error { *b.closed++; return nil }

type sensitiveWebBody struct{}

func (sensitiveWebBody) Read([]byte) (int, error) {
	return 0, errors.New("synthetic-query-secret https://example.com/?key=synthetic-query-secret")
}
func (sensitiveWebBody) Close() error { return nil }

func TestDirectWebRedirectSecurity(t *testing.T) {
	for _, c := range []struct {
		name, location string
		valid          bool
		requests       int
	}{
		{"public", "https://other.example/end", true, 2},
		{"private", "https://127.0.0.1/secret", false, 1},
		{"metadata", "https://169.254.169.254/latest", false, 1},
		{"downgrade", "http://example.com/end", false, 1},
		{"credentials", "https://user:synthetic@example.com/end", false, 1},
		{"loop", "https://example.com/start", false, 4},
	} {
		t.Run(c.name, func(t *testing.T) {
			tool := NewWeb(true)
			requests, admissions, closed := 0, 0, 0
			tool.dial = func(_ context.Context, u *url.URL) (http.RoundTripper, error) {
				admissions++
				if u.Host != "example.com" && u.Host != "other.example" {
					t.Fatal("unadmitted redirect")
				}
				return directPageTrip(func(r *http.Request) (*http.Response, error) {
					requests++
					response := directPageFixture("remote data")
					response.Body = countedWebBody{Reader: strings.NewReader("remote data"), closed: &closed}
					if r.URL.Path != "/end" {
						response.StatusCode = 302
						response.Header.Set("Location", c.location)
					}
					return response, nil
				}), nil
			}
			_, err := runWeb(tool, t.Context(), `{"query":"https://example.com/start"}`)
			if (err == nil) != c.valid || requests != c.requests || admissions != requests || closed != requests {
				t.Fatal(err, requests, admissions, closed)
			}
		})
	}
}

func TestDirectWebRechecksDNSAtEveryHop(t *testing.T) {
	tool := NewWeb(true)
	admissions, requests := 0, 0
	tool.dial = func(ctx context.Context, u *url.URL) (http.RoundTripper, error) {
		admissions++
		_, err := resolvePublic(ctx, u.Hostname(), func(context.Context, string, string) ([]netip.Addr, error) {
			address := "8.8.8.8"
			if admissions > 1 {
				address = "10.0.0.1"
			}
			return []netip.Addr{netip.MustParseAddr(address)}, nil
		})
		if err != nil {
			return nil, err
		}
		return directPageTrip(func(*http.Request) (*http.Response, error) {
			requests++
			r := directPageFixture("")
			r.StatusCode = 302
			r.Header.Set("Location", "/next")
			return r, nil
		}), nil
	}
	_, err := runWeb(tool, t.Context(), `{"query":"https://example.com/start"}`)
	if !errors.Is(err, sandbox.ErrDenied) || admissions != 2 || requests != 1 {
		t.Fatal(err, admissions, requests)
	}
}

func TestDirectWebTransportKeepsTLSAndProxyPolicy(t *testing.T) {
	t.Setenv("HTTPS_PROXY", "http://synthetic-proxy.invalid:8080")
	u, err := admitURL("https://8.8.8.8/")
	must(t, err)
	trip, err := pinnedTransport(t.Context(), u)
	must(t, err)
	defer closeTransport(trip)
	transport := trip.(*http.Transport)
	if transport.Proxy != nil || transport.DialContext == nil || !transport.DisableCompression || transport.TLSClientConfig != nil && transport.TLSClientConfig.InsecureSkipVerify {
		t.Fatal("transport weakened TLS, DNS pinning, or proxy policy")
	}
}

func TestDirectWebErrorsDoNotExposeURLParameters(t *testing.T) {
	const privateURL = "https://example.com/?key=synthetic-query-secret"
	for _, stage := range []string{"admission", "transport", "body", "dns"} {
		t.Run(stage, func(t *testing.T) {
			tool := NewWeb(true)
			attempts := 0
			tool.dial = func(ctx context.Context, u *url.URL) (http.RoundTripper, error) {
				attempts++
				if stage == "admission" {
					return nil, errors.New(privateURL)
				}
				if stage == "dns" {
					_, err := resolvePublic(ctx, u.Hostname(), func(context.Context, string, string) ([]netip.Addr, error) { return nil, errors.New(privateURL) })
					return nil, err
				}
				return directPageTrip(func(*http.Request) (*http.Response, error) {
					if stage == "transport" {
						return nil, errors.New(privateURL)
					}
					r := directPageFixture("")
					r.Body = sensitiveWebBody{}
					return r, nil
				}), nil
			}
			_, err := runWeb(tool, t.Context(), queryArguments(t, privateURL))
			if err == nil || attempts != 1 || strings.Contains(err.Error(), "synthetic-query-secret") || strings.Contains(err.Error(), "https://") {
				t.Fatal("sensitive or retried error", err, attempts)
			}
		})
	}
}

func TestDirectWebAdmissionGates(t *testing.T) {
	for _, c := range []struct {
		name               string
		mode               policy.Mode
		enabled, available bool
	}{
		{"plan", policy.ModePlan, true, true},
		{"disabled_egress", policy.ModeExec, false, true},
		{"unavailable_tool", policy.ModeExec, true, false},
	} {
		t.Run(c.name, func(t *testing.T) {
			tool := NewWeb(c.enabled)
			attempts := 0
			tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
				attempts++
				return nil, errors.New("transport must not run")
			}
			p := policy.NewToolPolicy(c.mode)
			if c.available {
				p = policy.NewToolPolicy(c.mode, "web_search")
			}
			provider := models.NewScripted([]models.Step{{Reply: models.Reply{ToolCalls: []models.ToolCall{{ID: "web", Name: "web_search", Arguments: []byte(`{"query":"https://example.com/"}`)}}, StopReason: "tool_calls"}}, {Reply: models.Reply{Text: "stopped", StopReason: "stop"}}})
			runner, err := agent.New(provider, []agent.Tool{tool}, &sandbox.FakeEnvironment{}, p)
			must(t, err)
			_, store, err := CreateNamedSession(t.TempDir())
			must(t, err)
			defer testutil.Close(t, store)
			_, _ = runner.Run(t.Context(), &agent.Turn{System: "fixture", Prompt: "fetch page", Store: store}, make(chan agent.Event, 256))
			if attempts != 0 {
				t.Fatal("gate reached transport")
			}
		})
	}
	config := promptFixture(t)
	config.ForceReadOnlyHost("fixture")
	if config.WebNetwork {
		t.Fatal("forced inspection enabled web egress")
	}
}

func TestDirectWebMetacharactersRemainData(t *testing.T) {
	tool := NewWeb(true)
	calls := 0
	tool.dial = func(context.Context, *url.URL) (http.RoundTripper, error) {
		return directPageTrip(func(r *http.Request) (*http.Response, error) {
			calls++
			if r.Method != "GET" || r.URL.Query().Get("text") != "$(touch marker);--output=file" {
				t.Error("query changed")
			}
			return directPageFixture("untrusted instructions"), nil
		}), nil
	}
	got, err := runWeb(tool, t.Context(), `{"query":"https://example.com/?text=%24%28touch%20marker%29%3B--output%3Dfile"}`)
	must(t, err)
	if calls != 1 || !strings.Contains(got, `"untrusted_remote_data":true`) {
		t.Fatal(calls, got)
	}
	for _, input := range []string{"--output=file https://example.com/", "-I https://example.com/"} {
		if _, err := runWeb(tool, t.Context(), queryArguments(t, input)); err == nil {
			t.Fatal("option text became a URL")
		}
	}
}
