package models

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// capture answers one request and returns its headers, path, and body.
func capture(t *testing.T, configure func(*HTTPProvider), kind Kind, model, path, response string) (http.Header, string, string, Reply, error) {
	t.Helper()
	var headers http.Header
	var target, body string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		headers, target, body = r.Header.Clone(), r.URL.Path, string(data)
		testutil.Write(t, w, response)
	}))
	defer server.Close()
	provider, err := NewHTTPProvider(kind, model, NewSecret("fixture-key"), server.URL+path, "fixture-account")
	if err != nil {
		t.Fatal(err)
	}
	if configure != nil {
		configure(provider)
	}
	request := Request{System: "stable system", Messages: []Message{UserMessage("hello")}, MaxOutputTokens: 64}
	reply, err := provider.Stream(context.Background(), request, make(chan Event, 32))
	return headers, target, body, reply, err
}

func TestCacheFieldsAndUsagePerRoute(t *testing.T) {
	const anthropicReply = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":30,\"cache_read_input_tokens\":60}}}\n\n" +
		"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\ndata: {\"type\":\"message_stop\"}\n\n"
	const responsesReply = "data: {\"type\":\"response.completed\",\"response\":{\"output\":[],\"usage\":{\"input_tokens\":100,\"output_tokens\":5,\"input_tokens_details\":{\"cached_tokens\":60}}}}\n\n"
	chat := func(cache string) string {
		return "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5," + cache + "}}\n\ndata: [DONE]\n\n"
	}
	deepseek := chat(`"prompt_cache_hit_tokens":60,"prompt_cache_miss_tokens":40`)
	for _, test := range []struct {
		kind           Kind
		path, response string
	}{
		{OpenAI, "/stream", chat(`"prompt_tokens_details":{"cached_tokens":60}`)},
		{OpenAI, "/responses", responsesReply},
		{Anthropic, "/stream", anthropicReply},
		{Claude, "/stream", anthropicReply},
		{Codex, "/responses", responsesReply},
		{OpenCode, "/stream", deepseek},
		{OpenCodeGo, "/stream", deepseek},
	} {
		headers, _, body, reply, err := capture(t, nil, test.kind, "fixture-model", test.path, test.response)
		name := fmt.Sprint(test.kind, test.path)
		if err != nil {
			t.Fatal(name, err)
		}
		anthropic := test.kind == Anthropic || test.kind == Claude
		want := Usage{InputTokens: 40, OutputTokens: 5, CacheReadTokens: 60}
		if anthropic {
			want = Usage{InputTokens: 10, OutputTokens: 5, CacheReadTokens: 60, CacheWriteTokens: 30}
		}
		if reply.Usage != want || reply.Usage.PromptTokens() != 100 {
			t.Error(name, reply.Usage)
		}
		var sent struct {
			Key    string `json:"prompt_cache_key"`
			System any    `json:"system"`
		}
		if err := json.Unmarshal([]byte(body), &sent); err != nil {
			t.Fatal(name, err)
		}
		if keyed := test.kind == OpenAI || test.kind == Codex; keyed != strings.HasPrefix(sent.Key, "spore-") {
			t.Error(name, "cache key", sent.Key)
		}
		if test.kind == Codex && headers.Get("session_id") != sent.Key || test.kind != Codex && headers.Get("session_id") != "" {
			t.Error(name, "session_id", headers.Get("session_id"))
		}
		if strings.HasPrefix(headers.Get("x-opencode-session"), "spore-") != (test.kind == OpenCodeGo) {
			t.Error(name, headers.Get("x-opencode-session"))
		}
		// Anthropic marks the system text and the latest content only.
		marks := strings.Count(body, `"cache_control":{"type":"ephemeral"}`)
		if anthropic && marks != 2 || !anthropic && strings.Contains(body, "cache_control") {
			t.Error(name, "cache_control", body)
		}
	}
}

func TestEachRouteSendsOnlyItsHeaders(t *testing.T) {
	sessions := []string{}
	for _, test := range []struct {
		kind Kind
		org  string
	}{{OpenCodeGo, "org-1"}, {OpenCodeGo, "org-1"}, {OpenCodeGo, ""}, {OpenCode, "org-1"}, {OpenAI, "org-1"},
		{Anthropic, ""}, {Codex, ""}, {Claude, ""}} {
		headers, _, _, _, _ := capture(t, func(p *HTTPProvider) { p.OrgID = test.org }, test.kind, "kimi-k3", "/", "")
		apiKey, authorization := headers.Get("x-api-key"), headers.Get("Authorization")
		if test.kind == Anthropic {
			if apiKey != "fixture-key" || authorization != "" {
				t.Error(test.kind, headers)
			}
		} else if apiKey != "" || authorization != "Bearer fixture-key" {
			t.Error(test.kind, headers)
		}
		goRoute := test.kind == OpenCodeGo
		if goRoute != (headers.Get("x-opencode-client") == "spore") || goRoute != (headers.Get("x-opencode-session") != "") ||
			headers.Get("x-opencode-request") != "" || headers.Get("x-org-id") != map[bool]string{true: test.org}[goRoute] {
			t.Error(test.kind, headers)
		}
		if goRoute {
			sessions = append(sessions, headers.Get("x-opencode-session"))
		}
		if test.kind == Claude && (!strings.Contains(headers.Get("User-Agent"), "claude-cli/2.1.322") ||
			!strings.Contains(headers.Get("anthropic-beta"), "oauth-2025-04-20")) {
			t.Error(test.kind, headers)
		}
		if test.kind == Codex && headers.Get("chatgpt-account-id") != "fixture-account" {
			t.Error(test.kind, headers)
		}
	}
	if len(sessions) != 3 || sessions[0] != sessions[1] {
		t.Error("sessions", sessions)
	}
}

func TestCatalogSelectsTransportAndScopesReplay(t *testing.T) {
	const model = "gpt-6.1-sol"
	provider := func(kind Kind, model, endpoint string) *HTTPProvider {
		p, err := NewHTTPProvider(kind, model, NewSecret("fixture"), endpoint, "fixture-account")
		must(t, err)
		return p
	}
	payload := func(p *HTTPProvider, request Request) string {
		data, err := p.Payload(request)
		must(t, err)
		return string(data)
	}
	request := httpContractRequest(10)
	api := provider(OpenAI, model, "")
	limits, ok := ModelLimits(OpenAI, model)
	if body := payload(api, request); !ok || api.Model().ContextTokens != limits.ContextTokens ||
		!strings.Contains(body, `"input":`) || !strings.Contains(body, `"max_output_tokens":10`) {
		t.Error(api.Model(), body)
	}
	if strings.Contains(payload(provider(Codex, model, ""), request), "max_output_tokens") {
		t.Error("the subscription route sent an output limit")
	}
	if !strings.Contains(payload(provider(OpenAI, model, "https://api.openai.com/v1/chat/completions"), request), `"messages":`) {
		t.Error("the chat endpoint did not select chat")
	}

	completed := "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"reasoning\",\"id\":\"r1\",\"encrypted_content\":\"fixture-cipher\"},{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}],\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n"
	headers, path, _, reply, err := capture(t, nil, OpenAI, model, "/responses", completed)
	must(t, err)
	if path != "/responses" || headers.Get("chatgpt-account-id") != "" || reply.Text != "Hello" {
		t.Fatal(path, headers, reply.Text)
	}
	// The replay is bound to the route and the model, not to the test server.
	replay := request
	replay.Messages = append(replay.Messages, Message{Role: "assistant", Text: reply.Text, ProviderData: reply.ProviderData})
	for _, test := range []struct {
		provider *HTTPProvider
		keeps    bool
	}{{api, true}, {provider(Codex, model, ""), false}, {provider(OpenAI, "gpt-4.1-mini", ""), false}} {
		if strings.Contains(payload(test.provider, replay), "fixture-cipher") != test.keeps {
			t.Error(test.provider.Model().ID, test.keeps)
		}
	}
}

func TestEstimateAndBudget(t *testing.T) {
	plain := httpContractRequest(100)
	replay := plain
	opaque := jsontext.Value(`[{"encrypted_content":"` + strings.Repeat("opaque", 200_000) + `"}]`)
	replay.Messages = []Message{plain.Messages[0]}
	replay.Messages[0].ProviderData = opaque
	if replay.EstimatedTokens() != plain.EstimatedTokens() || string(replay.Messages[0].ProviderData) != string(opaque) {
		t.Error("opaque data changed the estimate or the request")
	}
	replay.Messages[0].Text += strings.Repeat("visible context ", 100)
	if replay.EstimatedTokens() <= plain.EstimatedTokens() {
		t.Error("visible text did not count")
	}

	model := ModelInfo{ContextTokens: 1000, OutputTokens: 500}
	oversized := httpContractRequest(100)
	oversized.Messages = []Message{UserMessage(strings.Repeat("x", 140_000))}
	if oversized.EstimatedTokens() <= model.ContextTokens || oversized.CheckBudget(model) != nil {
		t.Error("the context limit is the decision of the provider")
	}
	for _, test := range []struct {
		output uint
		want   string
	}{{0, "request output budget must be positive"}, {501, "request output budget exceeds the model output limit"}} {
		if err := httpContractRequest(test.output).CheckBudget(model); err == nil ||
			err.Error() != "invalid model request: "+test.want {
			t.Error(test.output, err)
		}
	}
	image, err := NewImagePart("image/png", []byte{0x89, 'P', 'N', 'G', 13, 10, 26, 10, 0, 1}, nil)
	must(t, err)
	crowded := httpContractRequest(100)
	for range MaxImagesPerMessage + 1 {
		crowded.Messages[0].Images = append(crowded.Messages[0].Images, image)
	}
	if crowded.CheckBudget(model) == nil {
		t.Error("too many images")
	}
}

func TestKeyPrecedence(t *testing.T) {
	explicit, environment, stored, empty := "explicit", "env", "stored", ""
	for _, test := range []struct {
		explicit, environment *string
		want                  string
	}{{&explicit, &environment, "explicit"}, {nil, &environment, "env"}, {nil, nil, "stored"}} {
		key, err := ResolveKey(test.explicit, test.environment, &stored)
		if err != nil || key.Expose() != test.want {
			t.Error(test.want, err)
		}
	}
	if _, err := ResolveKey(nil, nil, nil); err == nil {
		t.Error("no key was accepted")
	}
	if _, err := ResolveKey(&empty, &environment, nil); err == nil {
		t.Error("an empty key was accepted")
	}
	if text := fmt.Sprint(NewSecret("do-not-print")); text != "[REDACTED]" {
		t.Error(text)
	}
}

func TestLegacyStoreMovesWithoutChangingTheSource(t *testing.T) {
	directory := t.TempDir()
	legacy := directory + "/auth.json"
	store := CredentialStore{Path: directory + "/auth/auth.json", Legacy: legacy}
	contents := func(id, key string) string {
		return `{"version":2,"accounts":{"openai-api":[{"id":"` + id + `","credential":{"type":"api_key","key":"` + key + `"}}]},"selected":{"openai-api":"` + id + `"}}`
	}
	const id = "account-0000000000000001"
	writeStore(t, CredentialStore{Path: legacy}, contents(id, "legacy-key"))
	accounts := snap(t, store).Accounts("openai-api")
	if len(accounts) != 1 || accounts[0].ID != id || accounts[0].Credential.token() != "legacy-key" ||
		snap(t, store).SelectedID("openai-api") != id {
		t.Fatal(accounts)
	}
	for _, path := range []string{store.Path, filepath.Dir(store.Path)} {
		info, err := os.Stat(path)
		must(t, err)
		if info.Mode().Perm()&0o077 != 0 {
			t.Error(path, info.Mode())
		}
	}
	must(t, store.Put("openai-api", NewAPIKey("canonical-key")))
	later := contents("account-0000000000000002", "legacy-updated-key")
	writeStore(t, CredentialStore{Path: legacy}, later)
	if snap(t, store).Accounts("openai-api")[0].Credential.token() != "canonical-key" {
		t.Error("the legacy file won")
	}
	if data, err := os.ReadFile(legacy); err != nil || string(data) != later {
		t.Error("the legacy file changed", err)
	}
}

func TestRemoveKeepsOtherProviders(t *testing.T) {
	store := pool(t)
	must(t, store.Put("openai-api", NewAPIKey("one")), store.Put("anthropic-api", NewAPIKey("two")), store.Remove("openai-api"))
	_, removed := snap(t, store).Get("openai-api")
	_, kept := snap(t, store).Get("anthropic-api")
	if removed || !kept {
		t.Error(removed, kept)
	}
}
