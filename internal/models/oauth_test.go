package models

import (
	"context"
	"encoding/base64"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestOAuthInput(t *testing.T) {
	for _, kind := range []Kind{Claude, Codex} {
		flow, err := BeginOAuth(kind)
		if err != nil {
			t.Fatal(err)
		}
		page, err := url.Parse(flow.AuthorizationURL())
		if err != nil {
			t.Fatal(err)
		}
		query := page.Query()
		state := query.Get("state")
		if state == "" || query.Get("code_challenge") == "" || query.Get("code_challenge_method") != "S256" ||
			strings.Contains(flow.AuthorizationURL(), flow.verifier.Expose()) {
			t.Fatal(flow.AuthorizationURL())
		}
		for _, input := range []string{"abc#" + state, " https://x/cb?code=abc&state=" + state} {
			if code, err := flow.ValidateInput(input); err != nil || code != "abc" {
				t.Error(input, code, err)
			}
		}
		// E2: a wrong state is rejected.
		for _, input := range []string{"abc", "abc#wrong", "#" + state, "https://x/cb?code=abc&state=wrong",
			strings.Repeat("a", 16385)} {
			if _, err := flow.ValidateInput(input); err == nil {
				t.Error("accepted", input[:min(len(input), 40)])
			}
		}
	}
	if _, err := BeginOAuth(OpenAI); err == nil {
		t.Error("an API route started OAuth")
	}
}

func codexToken(account string) string {
	claims := `{"https://api.openai.com/auth":{"chatgpt_account_id":"` + account + `"}}`
	return "h." + base64.RawURLEncoding.EncodeToString([]byte(claims)) + ".s"
}

func TestParseTokens(t *testing.T) {
	parse := func(kind Kind, text string, previous *Credential) (Credential, error) {
		v, err := parseValue([]byte(text))
		if err != nil {
			t.Fatal(err)
		}
		return parseTokens(kind, v, previous)
	}
	got, err := parse(Codex, `{"access_token":"`+codexToken("acc")+`","refresh_token":"r","expires_in":100,"orgId":"o"}`, nil)
	if err != nil || *got.OAuth.AccountID != "acc" || *got.OAuth.OrgID != "o" || got.OAuth.ExpiresAt > Now()+40 {
		t.Fatal(got, err)
	}
	kept, err := parse(Claude, `{"access_token":"a","expires_in":100}`, &got)
	if err != nil || kept.OAuth.Refresh.Expose() != "r" || *kept.OAuth.OrgID != "o" || kept.OAuth.AccountID != nil {
		t.Fatal(kept, err)
	}
	for kind, text := range map[Kind]string{
		Claude: `{"refresh_token":"r","expires_in":1}`,
		Codex:  `{"access_token":"x.e30.y","refresh_token":"r","expires_in":1}`,
		OpenAI: `{"access_token":"a","refresh_token":"r","expires_in":0}`,
	} {
		if _, err := parse(kind, text, nil); err == nil {
			t.Error("accepted", text)
		}
	}
}

// refreshServer counts the refresh requests.
func refreshServer(t *testing.T, status int) (*SubscriptionProvider, *atomic.Int32) {
	var hits atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		hits.Add(1)
		time.Sleep(20 * time.Millisecond)
		w.WriteHeader(status)
		testutil.Write(t, w, `{"access_token":"new","refresh_token":"rotated","expires_in":3600}`)
	}))
	t.Cleanup(server.Close)
	store := CredentialStore{Path: t.TempDir() + "/auth.json"}
	err := store.Put("claude", Credential{OAuth: &OAuthCredential{Access: NewSecret("old"), Refresh: NewSecret("refresh")}})
	if err != nil {
		t.Fatal(err)
	}
	provider, err := NewSubscriptionProvider(Claude, "test", store, "")
	if err != nil {
		t.Fatal(err)
	}
	provider.tokenEndpoint = server.URL
	return provider, &hits
}

func firstAccount(t *testing.T, store CredentialStore) string {
	s, err := store.Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	return s.Accounts("claude")[0].ID
}

// E1: parallel refreshes use one request and keep the store valid.
func TestConcurrentRefresh(t *testing.T) {
	provider, hits := refreshServer(t, 200)
	id := firstAccount(t, provider.store)
	results := make(chan string)
	for range 4 {
		go func() {
			// A second instance stands for another process: it has its own lock handle.
			other := *provider
			credential, err := other.Credentials(context.Background(), id)
			if err != nil {
				t.Error(err)
				results <- ""
				return
			}
			results <- credential.token()
		}()
	}
	for range 4 {
		if token := <-results; token != "new" {
			t.Error(token)
		}
	}
	if hits.Load() != 1 {
		t.Error("refresh requests", hits.Load())
	}
}

// E1: two processes share one refresh and the store stays valid.
func TestRefreshFromTwoProcesses(t *testing.T) {
	if path := os.Getenv("SPORE_TEST_REFRESH_STORE"); path != "" {
		provider, err := NewSubscriptionProvider(Claude, "test", CredentialStore{Path: path}, "")
		if err != nil {
			t.Fatal(err)
		}
		provider.tokenEndpoint = os.Getenv("SPORE_TEST_REFRESH_URL")
		credential, err := provider.Credentials(context.Background(), firstAccount(t, provider.store))
		if err != nil || credential.token() != "new" {
			t.Fatal(err)
		}
		return
	}
	provider, hits := refreshServer(t, 200)
	var probes [2]*exec.Cmd
	for i := range probes {
		probes[i] = exec.Command(os.Args[0], "-test.run=^TestRefreshFromTwoProcesses$")
		probes[i].Env = append(os.Environ(), "SPORE_TEST_REFRESH_STORE="+provider.store.Path,
			"SPORE_TEST_REFRESH_URL="+provider.tokenEndpoint)
		probes[i].Stdout = os.Stderr
		if err := probes[i].Start(); err != nil {
			t.Fatal(err)
		}
	}
	for _, probe := range probes {
		if err := probe.Wait(); err != nil {
			t.Error(err)
		}
	}
	s, err := provider.store.Snapshot()
	if credential, _ := s.Get("claude"); err != nil || credential.token() != "new" || hits.Load() != 1 {
		t.Error("refresh requests", hits.Load(), err)
	}
}

func TestFailedRefreshKeepsTokens(t *testing.T) {
	provider, _ := refreshServer(t, 401)
	_, err := provider.Credentials(context.Background(), firstAccount(t, provider.store))
	if err == nil || strings.Contains(err.Error(), "refresh\"") {
		t.Fatal(err)
	}
	s, _ := provider.store.Snapshot()
	if credential, _ := s.Get("claude"); credential.token() != "old" {
		t.Error("the stored token changed")
	}
}

func TestSubscriptionRotation(t *testing.T) {
	var tokens []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		tokens = append(tokens, r.Header.Get("Authorization"))
		if len(tokens) == 1 {
			w.WriteHeader(429)
			return
		}
		testutil.Write(t, w, "data: {\"type\":\"message_stop\"}\n\n")
	}))
	defer server.Close()
	store := CredentialStore{Path: t.TempDir() + "/auth.json"}
	provider, err := NewSubscriptionProvider(Claude, "test", store, server.URL+"/v1/messages")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := provider.Stream(context.Background(), ask(), make(chan Event, 16)); err == nil {
		t.Fatal("a request ran without a login")
	}
	for _, token := range []string{"one", "two"} {
		_, err := store.AddAccount("claude", Credential{OAuth: &OAuthCredential{
			Access: NewSecret(token), Refresh: NewSecret(token + "r"), ExpiresAt: Now() + 600}}, nil)
		if err != nil {
			t.Fatal(err)
		}
	}
	provider.Rotation = true
	if _, err := provider.Stream(context.Background(), ask(), make(chan Event, 32)); err != nil {
		t.Fatal(err)
	}
	if strings.Join(tokens, ",") != "Bearer one,Bearer two" {
		t.Error(tokens)
	}
	s, _ := store.Snapshot()
	if s.Accounts("claude")[0].Health.State != HealthQuota {
		t.Error("the first account is not marked")
	}
}

func send(t *testing.T, address, request string) net.Conn {
	conn, err := net.Dial("tcp", address)
	if err != nil {
		t.Fatal(err)
	}
	testutil.Write(t, conn, request)
	return conn
}

func TestCallbackListener(t *testing.T) {
	flow, err := BeginOAuth(Codex)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := flow.listenOn("127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	address := listener.listener.Addr().String()
	_, port, _ := net.SplitHostPort(address)
	number, _ := strconv.Atoi(port)
	state := flow.state.Expose()
	valid := "GET /auth/callback?code=fixture-code&state=" + state + " HTTP/1.1\r\nHost: localhost:" + port + "\r\n\r\n"
	for _, invalid := range []string{
		strings.Replace(valid, state, "wrong", 1),
		strings.Replace(valid, "localhost", "evil.example", 1),
		strings.Replace(valid, "GET ", "POST ", 1),
		strings.Replace(valid, "/auth/callback?", "/other?", 1),
		strings.Replace(valid, "&state=", "&state="+state+"&state=", 1),
		strings.Replace(valid, "Host:", "Host: a\r\nHost:", 1),
	} {
		if _, ok := validateCallback(invalid, state, number); ok {
			t.Error("accepted", invalid)
		}
	}
	if denied, ok := validateCallback(strings.Replace(valid, "code=fixture-code", "error=access_denied", 1), state, number); !ok || !errors.Is(denied.Err, context.Canceled) {
		t.Error("refusal")
	}
	bad := send(t, address, strings.Replace(valid, state, "wrong", 1))
	answer, _ := io.ReadAll(bad)
	if !strings.Contains(string(answer), "400 Bad Request") {
		t.Fatal(string(answer))
	}
	good := send(t, address, valid)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	callback, ok := listener.Receive(ctx)
	if !ok {
		t.Fatal("no callback")
	}
	if code, err := flow.ValidateInput(callback.Input.Expose()); err != nil || code != "fixture-code" {
		t.Fatal(code, err)
	}
	must(t, good.SetReadDeadline(time.Now().Add(30*time.Millisecond)))
	if _, err := good.Read(make([]byte, 1)); err == nil {
		t.Error("the browser got an answer before the reply")
	}
	must(t, good.SetReadDeadline(time.Now().Add(5*time.Second)))
	callback.Reply(true)
	answer, _ = io.ReadAll(good)
	if !strings.Contains(string(answer), "200 OK") || !strings.Contains(string(answer), "Signed in") ||
		strings.Contains(string(answer), state) || strings.Contains(string(answer), "fixture-code") {
		t.Error(string(answer))
	}
	listener.Close()
	again, err := net.Listen("tcp", address)
	if err != nil {
		t.Fatal("the port is still open", err)
	}
	must(t, again.Close())
}

func TestDeviceLogin(t *testing.T) {
	var polls atomic.Int32
	orgs := `{"orgs":[{"id":"o1","name":"One"},{"id":"o1"}]}`
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		switch r.URL.Path {
		case "/console/auth/device/code":
			testutil.Write(t, w, `{"device_code":"dc","user_code":"AB CD","verification_uri":"/console/device","expires_in":99999,"interval":1}`)
		case "/console/auth/device/token":
			if strings.Contains(string(body), "refresh_token") {
				testutil.Write(t, w, `{"access_token":"a2","expires_in":100,"org_id":"o2"}`)
				return
			}
			if polls.Add(1) == 1 {
				w.WriteHeader(400)
				testutil.Write(t, w, `{"error":"authorization_pending","error_description":"secret"}`)
				return
			}
			testutil.Write(t, w, `{"access_token":"a","refresh_token":"r","expires_in":100}`)
		case "/console/api/user":
			testutil.Write(t, w, `{"user":{"id":"u"}}`)
		case "/console/api/orgs":
			if r.Header.Get("Authorization") == "Bearer a2" {
				testutil.Write(t, w, `[{"id":"o2"}]`)
				return
			}
			testutil.Write(t, w, orgs)
		}
	}))
	defer server.Close()
	t.Setenv("SPORE_OPENCODE_CONSOLE_URL", server.URL+"/console/")
	flow, err := NewDeviceFlow(OpenCodeGo)
	if err != nil {
		t.Fatal(err)
	}
	authorization, err := flow.Start(context.Background())
	if err != nil || authorization.VerificationURL != server.URL+"/console/device?user_code=AB+CD" ||
		authorization.ExpiresIn != maxDeviceCodeLifetime || authorization.Interval != time.Second {
		t.Fatal(authorization.VerificationURL, err)
	}
	credential, err := flow.Wait(context.Background(), authorization)
	if err != nil || *credential.OAuth.OrgID != "o1" || *credential.OAuth.AccountID != "u" {
		t.Fatal(credential, err)
	}
	updated, err := flow.Refresh(context.Background(), credential)
	if err != nil || updated.OAuth.Refresh.Expose() != "r" || *updated.OAuth.OrgID != "o2" || *updated.OAuth.AccountID != "u" {
		t.Fatal(updated, err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := flow.Login(ctx); !errors.Is(err, context.Canceled) {
		t.Error(err)
	}
	if _, err := NewDeviceFlow(Codex); err == nil {
		t.Error("device login for Codex")
	}
	for _, bad := range []string{"http://example.com", "https://u:p@x", "https://x/#f", "https://x?q=1", "no"} {
		if _, err := DeviceFlowFor(bad); err == nil {
			t.Error("accepted", bad)
		}
	}
}

func TestDeviceResponses(t *testing.T) {
	base, _ := url.Parse(OpenCodeConsoleURL)
	for _, body := range []string{`x`, `{}`, `{"device_code":"d","user_code":"u","expires_in":1}`,
		`{"device_code":"d","user_code":"u","verification_uri":"javascript:x","expires_in":1}`,
		`{"device_code":"d","user_code":"u","verification_uri":"https://a:b@x","expires_in":1}`,
		`{"device_code":"d","user_code":"u","verification_uri":"/d","expires_in":0}`} {
		if _, err := parseDeviceCode([]byte(body), base); err == nil {
			t.Error("accepted", body)
		}
	}
	for text, want := range map[string]DeviceState{"slow_down": DeviceSlowDown, "expired_token": DeviceExpired, "access_denied": DeviceDenied} {
		if got, err := parseDeviceToken([]byte(`{"error":"` + text + `"}`)); err != nil || got.State != want {
			t.Error(text, got.State, err)
		}
	}
	for _, body := range []string{`{"error":"private"}`, `[]`, `{"access_token":"a","refresh_token":"r","expires_in":9999999}`} {
		_, err := parseDeviceToken([]byte(body))
		// Only an unknown error code shows the body. Token replies stay hidden.
		if err == nil || strings.Contains(err.Error(), "private") != strings.Contains(body, "private") {
			t.Error(body, err)
		}
	}
	two := "a"
	if _, err := selectOrg(nil, []string{"a", "b"}); err == nil {
		t.Error("an ambiguous scope passed")
	}
	if _, err := selectOrg(&two, []string{"b"}); err == nil {
		t.Error("a foreign scope passed")
	}
}
