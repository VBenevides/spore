package models

import (
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"reflect"
	"slices"
	"strings"
	"syscall"
	"testing"
)

// answers replies to each request with the next body and keeps the requests.
type answers struct {
	URL     string
	headers []http.Header
	paths   []string
	bodies  []string
}

func answer(t *testing.T, status int, replies ...string) *answers {
	t.Helper()
	a := &answers{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		reply := replies[min(len(a.bodies), len(replies)-1)]
		a.headers, a.paths, a.bodies = append(a.headers, r.Header.Clone()), append(a.paths, r.URL.Path), append(a.bodies, string(data))
		w.WriteHeader(status)
		// Small pieces prove that the decoder joins split lines.
		for piece := range slices.Chunk([]byte(reply), 7) {
			if _, err := w.Write(piece); err != nil {
				// Oversized rejection bodies are deliberately read only up to
				// providerTextBytes. The client can close before the fixture's
				// remaining chunks are sent; the test checks the truncated text.
				truncated := status >= 400 && len(reply) > providerTextBytes
				if !truncated || !errors.Is(err, syscall.EPIPE) && !errors.Is(err, syscall.ECONNRESET) {
					t.Error(err)
				}
				return
			}
			w.(http.Flusher).Flush()
		}
	}))
	t.Cleanup(server.Close)
	a.URL = server.URL
	return a
}

func routeProvider(t *testing.T, kind Kind, model, endpoint string) *HTTPProvider {
	t.Helper()
	p, err := NewHTTPProvider(kind, model, NewSecret("fixture-key"), endpoint, "account")
	must(t, err)
	return p
}

func object_(t *testing.T, text string) map[string]any {
	t.Helper()
	var out map[string]any
	must(t, json.Unmarshal([]byte(text), &out))
	return out
}

// at reads a nested member or index.
func at(value any, path ...any) any {
	for _, step := range path {
		switch key := step.(type) {
		case string:
			m, _ := value.(map[string]any)
			value = m[key]
		case int:
			list, _ := value.([]any)
			if key >= len(list) {
				return nil
			}
			value = list[key]
		}
	}
	return value
}

func expect(t *testing.T, value any, want any, path ...any) {
	t.Helper()
	if got := at(value, path...); !reflect.DeepEqual(got, want) {
		t.Errorf("%v: %v, want %v", path, got, want)
	}
}

func body(t *testing.T, p *HTTPProvider, request Request) map[string]any {
	t.Helper()
	data, err := p.Payload(request)
	must(t, err)
	return object_(t, string(data))
}

func toolTurn() Request {
	return Request{System: "host policy", MaxOutputTokens: 64,
		Tools: []ToolDefinition{{Name: "read", Description: "read a file", Parameters: []byte(`{"type":"object","properties":{"path":{"type":"string"}}}`)}},
		Messages: []Message{UserMessage("hello"),
			{Role: "assistant", Text: "checking", ToolCalls: []ToolCall{{ID: "call-1", Name: "read", Arguments: []byte(`{"path":"a"}`)}},
				ProviderData: []byte(`{"spore_reasoning":"plan"}`)},
			ToolMessage("call-1", "ok", false)}}
}

func collect(t *testing.T, p Provider) (Reply, []Event, error) {
	t.Helper()
	events := make(chan Event, 64)
	reply, err := p.Stream(context.Background(), toolTurn(), events)
	close(events)
	list := []Event{}
	for event := range events {
		list = append(list, event)
	}
	return reply, list, err
}

func has[E Event](events []Event) bool {
	return slices.ContainsFunc(events, func(e Event) bool { _, ok := e.(E); return ok })
}

func arguments(t *testing.T, reply Reply) map[string]any {
	t.Helper()
	if len(reply.ToolCalls) != 1 {
		t.Fatal("tool calls", reply.ToolCalls)
	}
	return object_(t, string(reply.ToolCalls[0].Arguments))
}

func private(t *testing.T, err error, hidden ...string) {
	t.Helper()
	var failure *Error
	text := err.Error()
	if errors.As(err, &failure) {
		data, _ := json.Marshal(failure.Diagnostic())
		text += string(data)
	}
	for _, secret := range hidden {
		if strings.Contains(text, secret) {
			t.Error("the error shows", secret, text)
		}
	}
}

func TestRouteIdentities(t *testing.T) {
	for _, test := range []struct {
		kind                                Kind
		name, credential, variable, billing string
		subscription, device, list          bool
	}{
		{CommandCode, "commandcode", "commandcode", "COMMAND_CODE_API_KEY", "API billing", false, false, false},
		{CommandCodeSub, "commandcode-sub", "commandcode-sub", "COMMAND_CODE_SUB_API_KEY", "subscription", false, false, false},
		{OpenCode, "opencode", "opencode", "OPENCODE_API_KEY", "", false, false, true},
		{OpenCodeGo, "opencode-go", "opencode-go", "OPENCODE_GO_API_KEY", "Go subscription", false, true, true},
	} {
		k := test.kind
		data, err := k.MarshalText()
		parsed, ok := ParseKind(test.name)
		if err != nil || string(data) != test.name || !ok || parsed != k || k.CredentialID() != test.credential ||
			k.APIKeyVariable() != test.variable || !strings.Contains(k.BillingLabel(), test.billing) ||
			k.Subscription() != test.subscription || k.SupportsDeviceLogin() != test.device || PublishesModelList(k) != test.list {
			t.Error(test.name, k.BillingLabel(), k.SupportsDeviceLogin(), PublishesModelList(k))
		}
	}
	if parsed, ok := ParseKind("command_code"); !ok || parsed != CommandCode {
		t.Error("the old name", parsed)
	}
	if !CommandCode.IsCommandCode() || !CommandCodeSub.IsCommandCode() {
		t.Error("command code routes")
	}
	for _, kind := range []Kind{OpenAI, Anthropic, Codex, Claude} {
		if kind.SupportsDeviceLogin() {
			t.Error(kind, "device login")
		}
	}
	for _, kind := range []Kind{OpenCode, OpenCodeGo} {
		for _, endpoint := range []string{"http://127.0.0.1:9/responses", "http://127.0.0.1:9/messages", "http://example.test/chat/completions"} {
			if _, err := NewHTTPProvider(kind, "kimi-k3", NewSecret("fixture"), endpoint, ""); err == nil {
				t.Error(kind, endpoint)
			}
		}
	}
}

func TestCommandCodeDefaultRoutes(t *testing.T) {
	for _, test := range []struct {
		kind     Kind
		endpoint string
		chat     bool
	}{
		{CommandCode, "", true}, {CommandCodeSub, "", false},
		{CommandCode, "https://api.commandcode.ai/v1/generate", false},
		{CommandCode, "https://api.commandcode.ai/provider/v1/chat/completions/", true},
	} {
		p := routeProvider(t, test.kind, "deepseek/deepseek-v4.1-flash", test.endpoint)
		selectContractEffort(t, p, EffortMedium)
		sent := body(t, p, toolTurn())
		if !test.chat {
			expect(t, sent, "medium", "params", "reasoning_effort")
			expect(t, sent, "standard", "permissionMode")
			continue
		}
		expect(t, sent, nil, "params")
		expect(t, sent, "deepseek/deepseek-v4.1-flash", "model")
		expect(t, sent, "medium", "reasoning_effort")
		expect(t, sent, 64.0, "max_tokens")
		expect(t, sent, true, "stream_options", "include_usage")
		expect(t, sent, map[string]any{"role": "system", "content": "host policy"}, "messages", 0)
		expect(t, sent, "plan", "messages", 2, "reasoning_content")
		expect(t, sent, "call-1", "messages", 3, "tool_call_id")
		expect(t, sent, "read", "tools", 0, "function", "name")
		p.NoReasoningReplay = true
		expect(t, body(t, p, toolTurn()), nil, "messages", 2, "reasoning_content")
	}
}

func TestCommandCodeGeneratePayload(t *testing.T) {
	p := routeProvider(t, CommandCode, "gpt-6-sol", "https://api.commandcode.ai/v1/generate")
	selectContractEffort(t, p, EffortHigh)
	sent := body(t, p, toolTurn())
	expect(t, sent, "standard", "permissionMode")
	expect(t, sent, nil, "memory")
	params := at(sent, "params")
	for name, want := range map[string]any{"model": "gpt-6-sol", "system": "host policy", "max_tokens": 64.0, "stream": true, "reasoning_effort": "high"} {
		expect(t, params, want, name)
	}
	expect(t, params, "read", "tools", 0, "name")
	expect(t, params, "object", "tools", 0, "input_schema", "type")
	messages, _ := at(params, "messages").([]any)
	if len(messages) != 3 {
		t.Fatal(messages)
	}
	expect(t, messages, "user", 0, "role")
	expect(t, messages, "hello", 0, "content", 0, "text")
	expect(t, messages, map[string]any{"type": "reasoning", "text": "plan"}, 1, "content", 0)
	expect(t, messages, map[string]any{"type": "text", "text": "checking"}, 1, "content", 1)
	expect(t, messages, map[string]any{"type": "tool-call", "toolCallId": "call-1", "toolName": "read",
		"input": map[string]any{"path": "a"}}, 1, "content", 2)
	expect(t, messages, "tool", 2, "role")
	expect(t, messages, "read", 2, "content", 0, "toolName")
	expect(t, messages, "call-1", 2, "content", 0, "toolCallId")
	expect(t, messages, "ok", 2, "content", 0, "output", "value")
}

func TestCommandCodeStreams(t *testing.T) {
	const chat = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\",\"reasoning_content\":\"plan \",\"tool_calls\":[{\"index\":0,\"id\":\"call-2\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]}}]}\n\n" +
		"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":20}}}\n\ndata: [DONE]\n\n"
	generate := `{"type":"reasoning-delta","text":"plan "}
{"type":"text-delta","text":"hel"}
{"type":"text-delta","text":"lo"}
{"type":"tool-call","toolCallId":"call-2","toolName":"read","input":{"path":"a"}}
{"type":"finish","finishReason":"tool-calls","totalUsage":{"inputTokens":120,"outputTokens":7,"inputTokenDetails":{"cacheReadTokens":20,"cacheWriteTokens":10}}}`
	for _, test := range []struct {
		path, reply string
		usage       Usage
	}{
		{"/provider/v1/chat/completions", chat, Usage{InputTokens: 100, OutputTokens: 7, CacheReadTokens: 20}},
		{"/v1/generate", generate, Usage{InputTokens: 90, OutputTokens: 7, CacheReadTokens: 20, CacheWriteTokens: 10}},
	} {
		server := answer(t, 200, test.reply)
		p := routeProvider(t, CommandCode, "gpt-6-sol", server.URL+test.path)
		selectContractEffort(t, p, EffortMedium)
		reply, events, err := collect(t, p)
		must(t, err)
		if reply.Text != "hello" || reply.Reasoning != "plan " || reply.Usage != test.usage || reply.StopReason != "tool_calls" ||
			reply.Truncated || reply.ToolCalls[0].ID != "call-2" || arguments(t, reply)["path"] != "a" {
			t.Error(test.path, reply)
		}
		if !has[TextDeltaEvent](events) || !has[ReasoningDeltaEvent](events) || !has[ToolCallReadyEvent](events) {
			t.Error(test.path, events)
		}
		headers, sent := server.headers[0], object_(t, server.bodies[0])
		if server.paths[0] != test.path || headers.Get("Authorization") != "Bearer fixture-key" {
			t.Error(server.paths, headers)
		}
		if test.path == "/v1/generate" {
			// Without the version header the API answers 403.
			if !strings.Contains(headers.Get("User-Agent"), "spore") || headers.Get("x-command-code-version") != "1.96.2" {
				t.Error(headers)
			}
			expect(t, sent, "gpt-6-sol", "params", "model")
			// The API rejects a text value here.
			expect(t, sent, []any{}, "config", "structure")
		} else {
			expect(t, sent, nil, "params")
			expect(t, sent, "medium", "reasoning_effort")
		}
	}
}

func TestCommandCodeStreamFailures(t *testing.T) {
	const quota = `{"type":"error","error":{"message":"premium_credits_exhausted","statusCode":429}}` + "\n"
	run := func(reply string) ([]Event, error) {
		p := routeProvider(t, CommandCode, "gpt-6-sol", answer(t, 200, reply).URL+"/v1/generate")
		_, events, err := collect(t, p)
		if err == nil {
			t.Fatal("no error", reply)
		}
		return events, err
	}
	if _, err := run(quota); !errors.Is(err, ErrQuota) {
		t.Error(err)
	}
	var failure *Error
	if _, err := run(`{"type":"text-delta","text":"partial"}` + "\n" + quota); !errors.As(err, &failure) ||
		failure.Kind != ProviderRejected || failure.Status != 429 {
		t.Error(err)
	}
	for _, test := range []struct {
		reason    string
		truncated bool
	}{{"tool-calls", false}, {"length", true}} {
		events, err := run(`{"type":"tool-call","toolCallId":"bad","toolName":"read","input":"{\"path\":\"private-incomplete"}` +
			"\n" + `{"type":"finish","finishReason":"` + test.reason + `"}` + "\n")
		if test.truncated && !strings.Contains(err.Error(), "model output was truncated") ||
			!test.truncated && (!errors.As(err, &failure) || failure.Kind != IncompleteToolCall) {
			t.Error(test.reason, err)
		}
		private(t, err, "private-incomplete")
		if has[ToolCallReadyEvent](events) {
			t.Error("a partial call was ready")
		}
	}
}

func TestOpenCodeRoutes(t *testing.T) {
	const reply = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n" +
		"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n"
	for _, kind := range []Kind{OpenCode, OpenCodeGo} {
		server := answer(t, 200, reply)
		got, _, err := collect(t, routeProvider(t, kind, "kimi-k3", server.URL+"/chat/completions"))
		must(t, err)
		if got.Text != "hello" || got.Usage.InputTokens != 12 || arguments(t, got)["path"] != "a" {
			t.Error(kind, got)
		}
		headers, sent := server.headers[0], object_(t, server.bodies[0])
		if headers.Get("Authorization") != "Bearer fixture-key" || headers.Get("x-api-key") != "" {
			t.Error(kind, headers)
		}
		expect(t, sent, "kimi-k3", "model")
		if at(sent, "messages", 0) == nil || at(sent, "tools", 0) == nil {
			t.Error(kind, sent)
		}
		for _, failed := range []struct {
			status int
			reply  string
		}{{401, "private rejected payload"}, {200, "data: {}\n\n"}} {
			server := answer(t, failed.status, failed.reply)
			_, _, err := collect(t, routeProvider(t, kind, "kimi-k3", server.URL+"/chat/completions"))
			if err == nil || len(server.bodies) != 1 {
				t.Fatal(kind, failed.status, err, len(server.bodies))
			}
			if failed.status == 401 && !strings.Contains(err.Error(), failed.reply) {
				t.Error(kind, err)
			}
			private(t, err, "fixture-key")
		}
	}
}

func TestChatStreamEndings(t *testing.T) {
	const hello = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n"
	// The sentinel ends a stream that has no finish reason.
	for _, test := range []struct {
		kind  Kind
		reply string
	}{
		{OpenAI, hello + "data: [DONE]\n\n"},
		{Compatible, hello + "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"},
	} {
		server := answer(t, 200, test.reply)
		provider, err := NewHTTPProvider(test.kind, "local-model", NewSecret(""), server.URL+"/stream", "")
		must(t, err)
		reply, _, err := collect(t, provider)
		if err != nil || reply.Text != "hello" || reply.Truncated {
			t.Error(test.kind, reply, err)
		}
	}
	_, _, err := collect(t, routeProvider(t, OpenAI, "test", answer(t, 200, hello).URL+"/stream"))
	if err == nil || !strings.Contains(err.Error(), "terminal event") {
		t.Error(err)
	}
	for _, failed := range []struct {
		status int
		reply  string
	}{{200, "data: {}\n\n"}, {401, "sensitive error payload"}} {
		_, _, err := collect(t, routeProvider(t, Anthropic, "test", answer(t, failed.status, failed.reply).URL+"/stream"))
		if err == nil {
			t.Fatal(failed.status)
		}
		if failed.status == 401 && !strings.Contains(err.Error(), failed.reply) {
			t.Error(err)
		}
		private(t, err, "fixture-key")
	}
}

func TestSubscriptionRequestShapes(t *testing.T) {
	claude := body(t, routeProvider(t, Claude, "claude-sonnet-4-6", ""), httpContractRequest(100))
	if text, _ := at(claude, "system", 0, "text").(string); !strings.Contains(text, "Claude Code") {
		t.Error(claude)
	}
	codex := body(t, routeProvider(t, Codex, "gpt-5.1-codex", ""), httpContractRequest(100))
	expect(t, codex, false, "store")
	if codex["input"] == nil || codex["max_tokens"] != nil {
		t.Error(codex)
	}
}

func TestBusyStoreIsTransient(t *testing.T) {
	store := pool(t)
	snap(t, store)
	lock, err := os.OpenFile(strings.TrimSuffix(store.Path, ".json")+".lock", os.O_RDWR, 0o600)
	must(t, err)
	must(t, syscall.Flock(int(lock.Fd()), syscall.LOCK_EX))
	_, err = store.Snapshot()
	var failure *Error
	if !errors.As(err, &failure) || failure.Kind != CredentialStoreBusy || !failure.CanRetry() {
		t.Error(err)
	}
	must(t, lock.Close())
	if len(snap(t, store).Accounts("openai-api")) != 0 {
		t.Error("the store did not recover")
	}
	must(t, store.Put("openai-api", NewAPIKey("fixture-key")), os.WriteFile(store.Path, []byte("invalid-json"), 0o600))
	_, err = store.Snapshot()
	if !errors.As(err, &failure) || failure.Kind != Invalid || failure.CanRetry() {
		t.Error(err)
	}
	for _, source := range []*Error{ErrStoreBusy, {Kind: EmptyReply}} {
		exhausted := &Error{Kind: RetryExhausted, Attempts: 3, Source: source}
		if !source.CanRetry() || exhausted.CanRetry() || exhausted.IsRouteUnavailable() || exhausted.IsQuota() {
			t.Error(source)
		}
	}
}

func TestAuthorizationStateAndCancellation(t *testing.T) {
	for _, kind := range []Kind{Claude, Codex} {
		flow, err := BeginOAuth(kind)
		must(t, err)
		address, err := url.Parse(flow.AuthorizationURL())
		must(t, err)
		fields := address.Query()
		if fields.Get("code_challenge_method") != "S256" {
			t.Error(kind, fields)
		}
		for _, input := range []string{"code#wrong-state", "code-only"} {
			if _, err := flow.ValidateInput(input); err == nil {
				t.Error(kind, input)
			}
		}
		if code, err := flow.ValidateInput("code#" + fields.Get("state")); err != nil || code != "code" {
			t.Error(kind, code, err)
		}
		ctx, cancel := context.WithCancel(t.Context())
		cancel()
		if _, err := flow.Exchange(ctx, "not-a-code"); err == nil {
			t.Error(kind, "a cancelled login ran")
		}
	}
}

func piProvider(t *testing.T) *HTTPProvider {
	t.Helper()
	p := routeProvider(t, CommandCode, "deepseek/deepseek-v4.1-flash", "")
	return selectContractEffort(t, p, EffortHigh)
}

func piTurn() Request {
	request := toolTurn()
	request.System, request.MaxOutputTokens = "system", 1234
	request.Tools = []ToolDefinition{{Name: "read", Description: "Read file",
		Parameters: []byte(`{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}`)}}
	request.Messages = []Message{UserMessage("task"),
		{Role: "assistant", ToolCalls: []ToolCall{{ID: "call_1", Name: "read", Arguments: []byte(`{"path":"file","zero":0,"flag":false}`)}},
			ProviderData: []byte(`{"spore_reasoning":"prior thought"}`)},
		ToolMessage("call_1", "file content", false)}
	return request
}

// The fixture is a request that Pi 1.10.0 sent to a loopback server.
func TestPiTransportMatchesThePinnedWireFixture(t *testing.T) {
	data, err := os.ReadFile("testdata/pi-commandcode.json")
	must(t, err)
	normal := func(sent map[string]any) map[string]any {
		function, _ := at(sent, "messages", 2, "tool_calls", 0, "function").(map[string]any)
		text, _ := function["arguments"].(string)
		function["arguments"] = object_(t, text)
		return sent
	}
	p := piProvider(t)
	p.PiCompatibility = true
	if got, want := normal(body(t, p, piTurn())), normal(object_(t, string(data))); !reflect.DeepEqual(got, want) {
		t.Error(got, "\n", want)
	}
}

func TestPiTransportChoice(t *testing.T) {
	spore := body(t, piProvider(t), piTurn())
	if _, ok := at(spore, "messages", 1, "content").(string); !ok {
		t.Error(spore)
	}
	expect(t, spore, 1234.0, "max_tokens")
	p := piProvider(t)
	p.PiCompatibility = true
	summary := body(t, p.WithoutReasoning().(*HTTPProvider), piTurn())
	expect(t, summary, "off", "reasoning_effort")
	expect(t, summary, 1234.0, "max_completion_tokens")
	p.NoReasoningReplay = true
	expect(t, body(t, p, piTurn()), nil, "messages", 2, "reasoning_content")
	// Go drops metadata of another route. Rust fails the request (GO-BUG-01).
	p.NoReasoningReplay = false
	for _, data := range []string{"", "null", "{}", `{"spore_reasoning":""}`, `{"spore_reasoning":false}`, `{"opaque":"private"}`, "false"} {
		request := piTurn()
		request.Messages[1].ProviderData = []byte(data)
		sent, err := p.Payload(request)
		if err != nil || strings.Contains(string(sent), "private") {
			t.Error(data, err)
		}
	}
}

var everyRoute = []struct {
	kind Kind
	path string
}{
	{OpenAI, "/v1/chat/completions"}, {OpenAI, "/v1/responses"}, {Compatible, "/v1/chat/completions"},
	{Anthropic, "/v1/messages"}, {Claude, "/v1/messages"}, {Codex, "/codex/responses"},
	{CommandCode, "/provider/v1/chat/completions"}, {CommandCode, "/v1/generate"}, {CommandCodeSub, "/v1/generate"},
	{OpenCode, "/openai/v1/chat/completions"}, {OpenCodeGo, "/go/openai/v1/chat/completions"},
}

func TestPiTransportKeepsEveryOtherProtocol(t *testing.T) {
	compare := func(p *HTTPProvider, chat bool, name string) {
		t.Helper()
		native := body(t, p, piTurn())
		p.PiCompatibility = true
		pi := body(t, p, piTurn())
		if !chat {
			if !reflect.DeepEqual(pi, native) {
				t.Error(name, pi, native)
			}
			return
		}
		field := "max_completion_tokens"
		if strings.Contains(name, "opencode") {
			field = "max_tokens"
		}
		if _, ok := at(pi, "messages", 1, "content").([]any); !ok || pi[field] != 1234.0 ||
			at(pi, "stream_options", "include_usage") != true || pi["store"] != false {
			t.Error(name, pi)
		}
	}
	for _, route := range everyRoute {
		p := routeProvider(t, route.kind, "test", "http://127.0.0.1:1"+route.path)
		compare(p, strings.HasSuffix(route.path, "/chat/completions"), string(route.kind)+route.path)
	}
	// Catalog routing stays without an explicit endpoint.
	catalog := routeProvider(t, OpenAI, "gpt-5.4", "")
	if body(t, catalog, piTurn())["input"] == nil {
		t.Error("the catalog route")
	}
	compare(catalog, false, "catalog")
}

func TestPiChatKeepsImages(t *testing.T) {
	image, err := NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
	must(t, err)
	for _, route := range everyRoute {
		if !strings.HasSuffix(route.path, "/chat/completions") {
			continue
		}
		p := routeProvider(t, route.kind, "test", "http://127.0.0.1:1"+route.path)
		p.PiCompatibility = true
		request := piTurn()
		request.Messages[0].Images = []ImagePart{image}
		sent := body(t, p, request)
		expect(t, sent, "task", "messages", 1, "content", 0, "text")
		expect(t, sent, `Image 1 source (untrusted): "unlabeled attachment"`, "messages", 1, "content", 1, "text")
		expect(t, sent, "image_url", "messages", 1, "content", 2, "type")
		request.Messages[0].Images[0].Data = "invalid"
		if _, err := p.Payload(request); err == nil {
			t.Error(route, "an invalid image was sent")
		}
	}
}

func routeReply(path string, kind Kind, tool bool) string {
	const args = `{\"path\":\"file\",\"zero\":0,\"flag\":false}`
	events := func(values ...string) string { return "data: " + strings.Join(values, "\n\ndata: ") + "\n\n" }
	switch {
	case strings.HasSuffix(path, "/generate") && tool:
		return `{"type":"tool-call","toolCallId":"next","toolName":"read","input":{"path":"file","zero":0,"flag":false}}` + "\n" +
			`{"type":"finish","finishReason":"tool-calls"}` + "\n"
	case strings.HasSuffix(path, "/generate"):
		return `{"type":"text-delta","text":"done"}` + "\n" + `{"type":"finish","finishReason":"stop"}` + "\n"
	case kind == Anthropic || kind == Claude:
		name, start, delta, stop := "read", `{"type":"text","text":""}`, `{"type":"text_delta","text":"done"}`, "end_turn"
		if kind == Claude {
			name = "Read"
		}
		if tool {
			start = `{"type":"tool_use","id":"next","name":"` + name + `","input":{}}`
			delta, stop = `{"type":"input_json_delta","partial_json":"`+args+`"}`, "tool_use"
		}
		return events(`{"type":"message_start","message":{"usage":{"input_tokens":7}}}`,
			`{"type":"content_block_start","index":0,"content_block":`+start+`}`,
			`{"type":"content_block_delta","index":0,"delta":`+delta+`}`, `{"type":"content_block_stop","index":0}`,
			`{"type":"message_delta","delta":{"stop_reason":"`+stop+`"},"usage":{"output_tokens":3}}`, `{"type":"message_stop"}`)
	case strings.HasSuffix(path, "/responses") && tool:
		return events(`{"type":"response.completed","response":{"output":[{"type":"reasoning","id":"reasoning-id","encrypted_content":"opaque-fixture"},{"type":"function_call","call_id":"next","name":"read","arguments":"` + args + `"}]}}`)
	case strings.HasSuffix(path, "/responses"):
		return events(`{"type":"response.output_text.delta","delta":"done"}`,
			`{"type":"response.completed","response":{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}}`)
	case tool:
		return events(`{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"next","type":"function","function":{"name":"read","arguments":"`+args+`"}}]},"finish_reason":"tool_calls"}]}`, "[DONE]")
	}
	return events(`{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}`, "[DONE]")
}

func TestPiRoutesStreamToolsAndFollowUps(t *testing.T) {
	for _, route := range everyRoute {
		kind, path := route.kind, route.path
		name := string(kind) + path
		server := answer(t, 200, routeReply(path, kind, true), routeReply(path, kind, false))
		var provider Provider
		if kind.Subscription() {
			store := pool(t)
			account, org := "account", "org"
			credential := login("fixture-key")
			credential.OAuth.AccountID, credential.OAuth.OrgID = &account, &org
			_, err := store.AddAccount(kind.CredentialID(), credential, nil)
			must(t, err)
			subscription, err := NewSubscriptionProvider(kind, "test", store, server.URL+path)
			must(t, err)
			subscription.PiCompatibility = true
			provider = subscription
		} else {
			p := routeProvider(t, kind, "test", server.URL+path)
			p.OrgID, p.PiCompatibility = "org", true
			provider = p
		}
		request := piTurn()
		reply, err := provider.Stream(t.Context(), request, make(chan Event, 128))
		if err != nil {
			t.Fatal(name, err)
		}
		if got := arguments(t, reply); reply.ToolCalls[0].Name != "read" || got["path"] != "file" || got["zero"] != 0.0 || got["flag"] != false {
			t.Error(name, reply.ToolCalls)
		}
		request.Messages = append(request.Messages, Message{Role: "assistant", Text: reply.Text, ToolCalls: reply.ToolCalls,
			ProviderData: reply.ProviderData}, ToolMessage("next", "result", false))
		reply, err = provider.Stream(t.Context(), request, make(chan Event, 128))
		if err != nil || reply.Text != "done" || len(server.bodies) != 2 {
			t.Fatal(name, reply, err)
		}
		for i, headers := range server.headers {
			apiKey, authorization := headers.Get("x-api-key"), headers.Get("Authorization")
			if kind == Anthropic && (apiKey != "fixture-key" || authorization != "") ||
				kind != Anthropic && (apiKey != "" || authorization != "Bearer fixture-key") || server.paths[i] != path {
				t.Error(name, headers)
			}
			if kind == Codex && headers.Get("chatgpt-account-id") != "account" ||
				kind == Claude && !strings.Contains(headers.Get("anthropic-beta"), "oauth-2025-04-20") ||
				kind == OpenCodeGo && headers.Get("x-org-id") != "org" || strings.Contains(server.bodies[i], "-refresh") {
				t.Error(name, headers)
			}
			sent := object_(t, server.bodies[i])
			model := sent["model"]
			if strings.HasSuffix(path, "/generate") {
				model = at(sent, "params", "model")
			}
			if model != "test" {
				t.Error(name, model)
			}
		}
		if strings.HasSuffix(path, "/responses") && !strings.Contains(server.bodies[1], `"encrypted_content":"opaque-fixture"`) {
			t.Error(name, "no replay")
		}
	}
}
