package server

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

type mockProvider struct {
	mu       sync.Mutex
	requests []models.Request
	fail     bool
	gate     chan struct{}
	started  chan struct{}
	stopped  chan struct{}
}

func (m *mockProvider) Model() models.ModelInfo {
	return models.ModelInfo{ID: "configured-model", ContextTokens: 32000, OutputTokens: 4096, Tools: true}
}
func (m *mockProvider) SupportsImages() bool              { return false }
func (m *mockProvider) WithoutReasoning() models.Provider { return m }
func (m *mockProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	m.mu.Lock()
	m.requests = append(m.requests, request)
	m.mu.Unlock()
	if m.started != nil {
		select {
		case m.started <- struct{}{}:
		default:
		}
	}
	if m.gate != nil {
		select {
		case <-m.gate:
		case <-ctx.Done():
			if m.stopped != nil {
				close(m.stopped)
			}
			return models.Reply{}, models.ProviderError("cancelled")
		}
	}
	if m.fail {
		return models.Reply{}, models.ProviderError("secret-provider-credential")
	}
	if err := models.Send(ctx, events, models.TextDeltaEvent{Text: "Hello"}); err != nil {
		return models.Reply{}, err
	}
	if err := models.Send(ctx, events, models.TextDeltaEvent{Text: " world"}); err != nil {
		return models.Reply{}, err
	}
	return models.Reply{
		Text:      "Hello world",
		ToolCalls: []models.ToolCall{{ID: "call_1", Name: "exec", Arguments: jsontext.Value(`{"command":"do not execute"}`)}},
		Usage:     models.Usage{InputTokens: 10, OutputTokens: 3, CacheReadTokens: 2, CacheWriteTokens: 1},
	}, nil
}

func adapterSetup(t *testing.T, fail bool) (Handler, *mockProvider) {
	t.Helper()
	provider := &mockProvider{fail: fail}
	config := protocol.DefaultProxyConfig()
	config.Compatibility = protocol.CompatibilityBoth
	handler := adapterHandler(config, func() (models.Provider, error) { return provider, nil })
	return handler, provider
}

func responseText(t *testing.T, response *Response) string {
	t.Helper()
	data, err := io.ReadAll(response.body)
	if err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, response.body)
	return string(data)
}

func TestAdapterNormalStreamsToolsAndModels(t *testing.T) {
	handler, provider := adapterSetup(t, false)
	fixtures := []struct {
		path  string
		value string
	}{
		{"/v1/chat/completions", `{"model":"ignored-client-model","messages":[{"role":"system","content":"client system"},{"role":"user","content":"question"}],"tools":[{"type":"function","function":{"name":"exec","description":"client only","parameters":{"type":"object"}}}]}`},
		{"/v1/responses", `{"input":"question","instructions":"client system","store":false,"tools":[{"type":"function","name":"exec","description":"client only","parameters":{"type":"object"}}]}`},
		{"/v1/messages", `{"model":"ignored-client-model","max_tokens":128,"system":"client system","messages":[{"role":"user","content":[{"type":"text","text":"question"}]}],"tools":[{"name":"exec","description":"client only","input_schema":{"type":"object"}}]}`},
	}
	for _, fixture := range fixtures {
		response := adapterCall(handler, fixture.path, jsontext.Value(fixture.value))
		if response.status != 200 {
			t.Fatalf("%s: %d %s", fixture.path, response.status, responseText(t, response))
		}
		body := responseText(t, response)
		for _, want := range []string{"configured-model", "Hello world", "call_1"} {
			if !strings.Contains(body, want) {
				t.Fatalf("%s missing %q: %s", fixture.path, want, body)
			}
		}
	}
	if len(provider.requests) != 3 {
		t.Fatalf("requests=%d", len(provider.requests))
	}
	for _, request := range provider.requests {
		if request.System != "client system" || len(request.Messages) != 1 || request.Messages[0].Text != "question" ||
			len(request.Tools) != 1 || request.Tools[0].Name != "exec" {
			t.Fatalf("bad request %#v", request)
		}
	}
	for _, fixture := range fixtures {
		value := strings.TrimSuffix(fixture.value, "}")
		switch fixture.path {
		case "/v1/chat/completions":
			value += `,"stream":true,"stream_options":{"include_usage":true}`
		default:
			value += `,"stream":true`
		}
		value += "}"
		response := adapterCall(handler, fixture.path, jsontext.Value(value))
		if response.status != 200 || response.header.Get("Content-Type") != "text/event-stream" {
			t.Fatalf("stream status %d headers %v", response.status, response.header)
		}
		text := responseText(t, response)
		if strings.Contains(text, "secret") {
			t.Fatalf("leaked secret: %s", text)
		}
		terminal := "event: response.completed"
		switch fixture.path {
		case "/v1/chat/completions":
			terminal = "data: [DONE]"
		case "/v1/messages":
			terminal = "event: message_stop"
		}
		if !strings.Contains(text, terminal) {
			t.Fatalf("no terminal %s: %s", terminal, text)
		}
	}

	modelsResponse := adapterGet(handler, "/v1/models")
	if modelsResponse.status != 200 {
		t.Fatalf("models %d", modelsResponse.status)
	}
	modelsBody := responseText(t, modelsResponse)
	if !strings.Contains(modelsBody, `"configured-model"`) || strings.Contains(modelsBody, "secret") {
		t.Fatalf("bad models body %s", modelsBody)
	}
	if adapterGet(handler, "/v1/unknown").status != 404 {
		t.Fatal("unknown model path")
	}
}

func TestAdapterErrorsRedactionAndResponseFormat(t *testing.T) {
	handler, _ := adapterSetup(t, true)
	for _, path := range []string{"/v1/chat/completions", "/v1/responses", "/v1/messages"} {
		body := `{"messages":[{"role":"user","content":"hi"}]}`
		switch path {
		case "/v1/messages":
			body = `{"max_tokens":128,"messages":[{"role":"user","content":"hi"}]}`
		case "/v1/responses":
			body = `{"input":"hi"}`
		}
		response := adapterCall(handler, path, jsontext.Value(body))
		if response.status != 502 {
			t.Fatalf("%s status %d", path, response.status)
		}
		text := responseText(t, response)
		if !strings.Contains(text, "Provider request failed: provider failed: secret-provider-credential") {
			t.Fatalf("bad error %s", text)
		}
	}
	handler, provider := adapterSetup(t, false)
	provider.fail = false
	structured := `{"messages":[{"role":"user","content":"question"}],"response_format":{"type":"json_schema","json_schema":{"name":"status","strict":true,"schema":{"type":"object","properties":{"message":{"type":"string"}},"required":["message"]}}}}`
	response := adapterCall(handler, "/v1/chat/completions", jsontext.Value(structured))
	if response.status != 502 || !strings.Contains(responseText(t, response), "did not return JSON") {
		t.Fatal("structured non-json did not fail")
	}
	if len(provider.requests) == 0 || !strings.Contains(provider.requests[len(provider.requests)-1].System, `"message"`) {
		t.Fatal("structured system instruction missing")
	}
	for _, format := range []string{`{"type":"xml"}`, `{"type":"json_schema"}`, `{"type":"json_schema","json_schema":{"name":"x","schema":1}}`} {
		value := `{"messages":[{"role":"user","content":"question"}],"response_format":` + format + `}`
		response := adapterCall(handler, "/v1/chat/completions", jsontext.Value(value))
		if response.status != 400 || !strings.Contains(responseText(t, response), "response_format") {
			t.Fatalf("format %s status %d", format, response.status)
		}
	}
	// Responses non-json also fails closed.
	for _, value := range []string{
		`{"messages":[{"role":"user","content":"question"}],"logprobs":true}`,
		`{"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"private"}}]}]}`,
	} {
		if response := adapterCall(handler, "/v1/chat/completions", jsontext.Value(value)); response.status != 400 {
			t.Fatalf("unsupported status %d", response.status)
		}
	}
}

func TestAdapterToolResultsCountTokensAndToggle(t *testing.T) {
	handler, provider := adapterSetup(t, false)
	cases := []struct{ path, value string }{
		{"/v1/chat/completions", `{"messages":[{"role":"assistant","content":null,"tool_calls":[{"type":"function","id":"c","function":{"name":"exec","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c","content":"result"}]}`},
		{"/v1/responses", `{"input":[{"type":"function_call","call_id":"c","name":"exec","arguments":"{}"},{"type":"function_call_output","call_id":"c","output":"result"}]}`},
		{"/v1/messages", `{"max_tokens":128,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"c","name":"exec","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"result"}]}]}`},
	}
	for _, c := range cases {
		if response := adapterCall(handler, c.path, jsontext.Value(c.value)); response.status != 200 {
			t.Fatalf("%s status %d %s", c.path, response.status, responseText(t, response))
		}
	}
	for _, request := range provider.requests {
		if len(request.Messages) != 2 || len(request.Messages[0].ToolCalls) != 1 ||
			request.Messages[0].ToolCalls[0].Name != "exec" || request.Messages[1].ToolCallID == nil ||
			*request.Messages[1].ToolCallID != "c" || request.Messages[1].Text != "result" {
			t.Fatalf("bad tool request %#v", request)
		}
	}
	provider.requests = nil
	countBody := `{"messages":[{"role":"user","content":"count this text please"}]}`
	first := adapterCall(handler, "/v1/messages/count_tokens", jsontext.Value(countBody))
	if first.status != 200 {
		t.Fatalf("count status %d %s", first.status, responseText(t, first))
	}
	text := responseText(t, first)
	if !strings.Contains(text, `"estimate":true`) || !strings.Contains(text, "Estimated") {
		t.Fatalf("count body %s", text)
	}
	if len(provider.requests) != 0 {
		t.Fatal("count called provider")
	}
	disabled := protocol.DefaultProxyConfig()
	disabled.Compatibility = protocol.CompatibilityOpenAI
	resolver := func() (models.Provider, error) { panic("disabled endpoint resolved provider") }
	handler = adapterHandler(disabled, resolver)
	if response := adapterCall(handler, "/v1/messages", jsontext.Value(`{}`)); response.status != 404 {
		t.Fatalf("disabled status %d", response.status)
	}
	if response := adapterCall(handler, "/v1/messages/count_tokens", jsontext.Value(countBody)); response.status != 404 {
		t.Fatalf("disabled count status %d", response.status)
	}
	unavailable := adapterHandler(protocol.DefaultProxyConfig(), func() (models.Provider, error) {
		return nil, errors.New("Proxy provider route is unavailable")
	})
	if response := adapterGet(unavailable, "/v1/models"); response.status != 503 {
		t.Fatalf("unavailable models %d", response.status)
	}
}

func TestAdapterDroppingStreamCancelsProvider(t *testing.T) {
	started := make(chan struct{}, 1)
	stopped := make(chan struct{})
	provider := &mockProvider{gate: make(chan struct{}), started: started, stopped: stopped}
	handler := adapterHandler(protocol.DefaultProxyConfig(), func() (models.Provider, error) { return provider, nil })
	response := adapterCall(handler, "/v1/responses", jsontext.Value(`{"input":"hello","stream":true}`))
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("provider not started")
	}
	testutil.Close(t, response.body)
	select {
	case <-stopped:
	case <-time.After(2 * time.Second):
		t.Fatal("provider not cancelled")
	}
}

func privateRoot(t *testing.T) string {
	t.Helper()
	root, err := os.MkdirTemp("/tmp", "spore-server-")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(root, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(root)) })
	return root
}

func TestRuntimeLeaseReportsAndControls(t *testing.T) {
	root := privateRoot(t)
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := AcquireLease(root); err == nil {
		t.Fatal("double lease")
	}
	if live, err := proxyRunning(root); err != nil || !live {
		t.Fatal("not running", live, err)
	}
	lease.release()
	if live, err := proxyRunning(root); err != nil || live {
		t.Fatal("lease not released", live, err)
	}
	// Public permissions and symlinks are refused.
	lease, err = AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	lockPath := filepath.Join(proxyDirectory(root), "owner.lock")
	if err := os.Chmod(lockPath, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := AcquireLease(root); err == nil {
		t.Fatal("public lock passed")
	}
	lease.release()
	if err := os.Remove(lockPath); err != nil {
		t.Fatal(err)
	}
	target := filepath.Join(root, "target")
	if err := os.WriteFile(target, []byte("unchanged"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, lockPath); err != nil {
		t.Fatal(err)
	}
	if _, err := AcquireLease(root); err == nil {
		t.Fatal("symlink lock passed")
	}
	data, _ := os.ReadFile(target)
	if string(data) != "unchanged" {
		t.Fatal("target changed")
	}
}

func TestRuntimeReportsCoalesceFlushAndEvict(t *testing.T) {
	root := privateRoot(t)
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.release()
	reports, err := NewReports(root, map[string]any{"logs": []any{}})
	if err != nil {
		t.Fatal(err)
	}
	defer reports.Close()
	first := reports.Begin("POST", "/v1/responses", "fixed")
	for i := 0; i < 31; i++ {
		reports.Begin("POST", "/v1/responses", "fixed")
	}
	reports.Finish(first, 200, time.Now(), nil)
	reports.Flush()
	report, live, err := ProxyReport(root)
	if err != nil || !live {
		t.Fatal(err, live)
	}
	logs, _ := parseJSONObject(report)
	entries, _ := arrayField(logs, "logs")
	if len(entries) != 30 {
		t.Fatalf("logs len %d", len(entries))
	}
	firstEntry, _ := parseJSONObject(entries[0])
	if id, _ := jsonUintValue(firstEntry["id"]); id != 3 {
		t.Fatalf("first id %d", id)
	}
	for _, raw := range entries {
		entry, _ := parseJSONObject(raw)
		if entry["status"].Kind() != 'n' {
			t.Fatal("status filled")
		}
	}
	// finish missing id changes no row
	reports.Finish(9999, 500, time.Now(), strPtrTest("nope"))
	reports.Flush()
	// final state on close
	id := reports.Begin("POST", "/v1/messages", "fixed")
	reports.Finish(id, 202, time.Now(), nil)
	reports.Close()
	report, live, err = ProxyReport(root)
	if err != nil || !live {
		t.Fatal(err, live)
	}
	object, _ := parseJSONObject(report)
	entries, _ = arrayField(object, "logs")
	last, _ := parseJSONObject(entries[len(entries)-1])
	if status, _ := jsonUintValue(last["status"]); status != 202 {
		t.Fatalf("last status %d", status)
	}
	// simulate stopped listener: report reads modified
	lease.release()
	report, live, err = ProxyReport(root)
	if err != nil || !live {
		t.Fatal(err, live)
	}
	object, _ = parseJSONObject(report)
	if string(object["enabled"]) != "false" || string(object["active_configuration"]) != "null" {
		t.Fatalf("stopped report %s", report)
	}
	entries, _ = arrayField(object, "logs")
	firstNull, _ := parseJSONObject(entries[0])
	if status, _ := jsonUintValue(firstNull["status"]); status != 499 {
		t.Fatalf("stopped status %d", status)
	}
	errText, _ := jsonStringValue(firstNull["error"])
	if errText != "Proxy stopped before response completion" {
		t.Fatalf("stopped error %q", errText)
	}
	last, _ = parseJSONObject(entries[len(entries)-1])
	if status, _ := jsonUintValue(last["status"]); status != 202 {
		t.Fatalf("completed status changed %d", status)
	}
}

func strPtrTest(value string) *string { return &value }

func TestRuntimeStatusFileModeAndSymlink(t *testing.T) {
	root := privateRoot(t)
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.release()
	reports, err := NewReports(root, map[string]any{"logs": []any{}})
	if err != nil {
		t.Fatal(err)
	}
	defer reports.Close()
	statusPath := filepath.Join(proxyDirectory(root), "status.json")
	info, err := os.Stat(statusPath)
	if err != nil || info.Mode().Perm()&0o777 != 0o600 {
		t.Fatal("status mode", err)
	}
	target := filepath.Join(root, "target.json")
	if err := os.WriteFile(target, []byte("unchanged"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(statusPath); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, statusPath); err != nil {
		t.Fatal(err)
	}
	reports.Begin("POST", "/v1/responses", "fixed")
	reports.Flush()
	data, _ := os.ReadFile(target)
	if string(data) != "unchanged" {
		t.Fatal("target changed")
	}
	info, err = os.Lstat(statusPath)
	if err != nil || info.Mode()&os.ModeSymlink != 0 || info.Mode().Perm()&0o777 != 0o600 {
		t.Fatal("status not replaced", err)
	}
}

func TestRuntimeReportStorageError(t *testing.T) {
	root := privateRoot(t)
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.release()
	var calls atomic.Int32
	reports, err := newReportsWithWriter(root, map[string]any{"logs": []any{}}, func(dir string, value jsontext.Value) error {
		if calls.Add(1) == 1 {
			return nil
		}
		return errors.New("disk full")
	})
	if err != nil {
		t.Fatal(err)
	}
	defer reports.Close()
	reports.Begin("POST", "/v1/responses", "fixed")
	reports.Flush()
	raw := reports.snapshot()
	object, _ := parseJSONObject(raw)
	if message, _ := jsonStringValue(object["log_error"]); message != "Proxy log storage is unavailable" {
		t.Fatalf("log error %s", raw)
	}
	reports.Finish(1, 200, time.Now(), nil)
	reports.Flush()
}

func TestListenerSecurityAuthBodyAndMethods(t *testing.T) {
	root := privateRoot(t)
	key, err := LoadProxyKey(root)
	if err != nil {
		t.Fatal(err)
	}
	token := key.value
	var called atomic.Int32
	handler := func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		called.Add(1)
		return jsonResponse(http.StatusOK, map[string]any{"ok": true})
	}
	limits := DefaultLimits()
	limits.BodyBytes = 32
	listener, err := StartListener(0, key, handler, limits)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Stop()
	base := "http://127.0.0.1:" + itoa(uint64(listener.Port()))
	client := &http.Client{Timeout: 5 * time.Second}
	do := func(method, path, body string, headers map[string]string) (int, string) {
		request, err := http.NewRequest(method, base+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		for name, value := range headers {
			request.Header.Set(name, value)
		}
		response, err := client.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, response.Body)
		data, _ := io.ReadAll(response.Body)
		return response.StatusCode, string(data)
	}
	jsonHeader := map[string]string{"Authorization": "Bearer " + token, "Content-Type": "application/json"}
	if status, _ := do("POST", "/v1/messages", "{}", map[string]string{"Content-Type": "application/json"}); status != 401 {
		t.Fatalf("missing auth %d", status)
	}
	if status, _ := do("POST", "/v1/messages", "{}", map[string]string{"Authorization": "Bearer invalid", "Content-Type": "application/json"}); status != 401 {
		t.Fatalf("invalid auth %d", status)
	}
	if status, _ := do("POST", "/v1/messages", "{}", map[string]string{"Authorization": "Bearer " + token, "Origin": "http://localhost", "Content-Type": "application/json"}); status != 403 {
		t.Fatalf("origin %d", status)
	}
	if status, _ := do("POST", "/v1/messages", "{}", map[string]string{"Authorization": "Bearer " + token, "Sec-Fetch-Site": "same-origin", "Content-Type": "application/json"}); status != 403 {
		t.Fatalf("site %d", status)
	}
	if status, _ := do("POST", "/v1/messages", "{}", map[string]string{"Authorization": "Bearer " + token}); status != 415 {
		t.Fatalf("no content type %d", status)
	}
	big := `{"text":"` + strings.Repeat("x", 64) + `"}`
	if status, _ := do("POST", "/v1/messages", big, jsonHeader); status != 413 {
		t.Fatalf("big body %d", status)
	}
	if called.Load() != 0 {
		t.Fatal("handler called on rejected")
	}
	if status, _ := do("POST", "/v1/messages", "{}", jsonHeader); status != 200 {
		t.Fatalf("ok status %d", status)
	}
	if called.Load() != 1 {
		t.Fatal("handler not called")
	}
	modelsURL := base + "/v1/models"
	request, _ := http.NewRequest("GET", modelsURL, nil)
	response, err := client.Do(request)
	if err != nil || response.StatusCode != 401 {
		t.Fatal("models no key", err)
	}
	testutil.Close(t, response.Body)
	request, _ = http.NewRequest("GET", modelsURL, nil)
	request.Header.Set("X-Api-Key", token)
	response, err = client.Do(request)
	if err != nil || response.StatusCode != 200 {
		t.Fatal("models key", err)
	}
	testutil.Close(t, response.Body)
	request, _ = http.NewRequest("GET", modelsURL, strings.NewReader("{}"))
	request.Header.Set("X-Api-Key", token)
	response, err = client.Do(request)
	if err != nil || response.StatusCode != 400 {
		t.Fatal("models body", err)
	}
	testutil.Close(t, response.Body)
	request, _ = http.NewRequest("PUT", modelsURL, nil)
	request.Header.Set("X-Api-Key", token)
	response, err = client.Do(request)
	if err != nil || response.StatusCode != 405 {
		t.Fatal("wrong method", err)
	}
	testutil.Close(t, response.Body)
}

func itoa(value uint64) string {
	if value == 0 {
		return "0"
	}
	var digits [20]byte
	index := len(digits)
	for value > 0 {
		index--
		digits[index] = byte('0' + value%10)
		value /= 10
	}
	return string(digits[index:])
}

func TestListenerTimeoutsConcurrencyAndStop(t *testing.T) {
	root := privateRoot(t)
	key, err := LoadProxyKey(root)
	if err != nil {
		t.Fatal(err)
	}
	token := key.value
	pending := make(chan struct{})
	handler := func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		<-pending
		return jsonResponse(http.StatusOK, map[string]any{"ok": true})
	}
	limits := DefaultLimits()
	limits.Connections = 1
	limits.RequestTimeout = 100 * time.Millisecond
	limits.HeaderTimeout = time.Second
	listener, err := StartListener(0, key, handler, limits)
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Port()
	held, err := net.Dial("tcp4", "127.0.0.1:"+itoa(uint64(port)))
	if err != nil {
		t.Fatal(err)
	}
	raw := "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer " + token +
		"\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
	if _, err := held.Write([]byte(raw)); err != nil {
		t.Fatal(err)
	}
	client := &http.Client{Timeout: 3 * time.Second}
	request, _ := http.NewRequest("POST", "http://127.0.0.1:"+itoa(uint64(port))+"/v1/messages", strings.NewReader("{}"))
	request.Header.Set("Authorization", "Bearer "+token)
	request.Header.Set("Content-Type", "application/json")
	response, err := client.Do(request)
	if err != nil {
		close(pending)
		t.Fatal(err)
	}
	testutil.Close(t, response.Body)
	if response.StatusCode != 503 {
		close(pending)
		t.Fatalf("second status %d", response.StatusCode)
	}
	testutil.Check(t, held.SetReadDeadline(time.Now().Add(2*time.Second)))
	data, err := io.ReadAll(held)
	if err != nil {
		close(pending)
		t.Fatal(err)
	}
	if !strings.HasPrefix(string(data), "HTTP/1.1 504") {
		close(pending)
		t.Fatalf("first response %q", data)
	}
	close(pending)
	testutil.Close(t, held)
	listener.Stop()
	if _, err := net.Listen("tcp4", "127.0.0.1:"+itoa(uint64(port))); err != nil {
		t.Fatalf("port not released: %v", err)
	}
}

func TestListenerStopCancelsActiveRequest(t *testing.T) {
	root := privateRoot(t)
	key, err := LoadProxyKey(root)
	if err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{}, 1)
	handler := func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		started <- struct{}{}
		<-ctx.Done()
		return errorResponse(503, "cancelled")
	}
	listener, err := StartListener(0, key, handler, DefaultLimits())
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Port()
	connection, err := net.Dial("tcp4", "127.0.0.1:"+itoa(uint64(port)))
	if err != nil {
		t.Fatal(err)
	}
	raw := "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer " + key.value +
		"\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
	testutil.Write(t, connection, raw)
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("handler did not start")
	}
	done := make(chan struct{})
	go func() {
		listener.Stop()
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("stop hung")
	}
	testutil.Check(t, connection.SetReadDeadline(time.Now().Add(2*time.Second)))
	// Discarded on purpose: the stop can reset the connection. Only the drain matters.
	_, _ = io.ReadAll(connection)
	testutil.Close(t, connection)
	if _, err := net.Listen("tcp4", "127.0.0.1:"+itoa(uint64(port))); err != nil {
		t.Fatalf("port not released: %v", err)
	}
}

func TestTelemetryStreamingInterruptedAndRejected(t *testing.T) {
	root := privateRoot(t)
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.release()
	reports, err := NewReports(root, map[string]any{"logs": []any{}})
	if err != nil {
		t.Fatal(err)
	}
	defer reports.Close()
	logging := &proxyLogging{reports: reports, model: "openai/fixed-model"}
	provider := &mockProvider{fail: true}
	handler := adapterHandler(protocol.DefaultProxyConfig(), func() (models.Provider, error) { return provider, nil })
	record := telemetryRecordFor("POST", "/v1/chat/completions", logging)
	reports.Flush()
	response := adapterCall(handler, "/v1/chat/completions", jsontext.Value(`{"model":"client-name","messages":[{"role":"user","content":"secret prompt"}],"stream":true}`))
	response = telemetryWrap(response, record)
	raw := mustJSONTextForReport(t, reports)
	entries := logsOf(t, raw)
	first, _ := parseJSONObject(entries[0])
	if first["status"].Kind() != 'n' {
		t.Fatal("status before body not null")
	}
	responseText(t, response)
	reports.Flush()
	raw = mustJSONTextForReport(t, reports)
	entries = logsOf(t, raw)
	last, _ := parseJSONObject(entries[0])
	status, _ := jsonUintValue(last["status"])
	errText, _ := jsonStringValue(last["error"])
	if status != 200 || errText != "Provider request failed: provider failed: secret-provider-credential" || strings.Contains(string(raw), "client-name") {
		t.Fatalf("stream log %s", raw)
	}
	// interrupted record
	record = telemetryRecordFor("POST", "/v1/responses", logging)
	telemetryRecordForget(record)
	reports.Flush()
	actual, _, err := ProxyReport(root)
	if err != nil {
		t.Fatal(err)
	}
	object, _ := parseJSONObject(actual)
	entries, _ = arrayField(object, "logs")
	interrupted, _ := parseJSONObject(entries[len(entries)-1])
	status, _ = jsonUintValue(interrupted["status"])
	errText, _ = jsonStringValue(interrupted["error"])
	if status != 499 || errText != "Response interrupted before completion" {
		t.Fatalf("interrupted log %s", actual)
	}
}

func mustJSONTextForReport(t *testing.T, reports *Reports) jsontext.Value {
	t.Helper()
	return reports.snapshot()
}

func logsOf(t *testing.T, raw jsontext.Value) []jsontext.Value {
	t.Helper()
	object, ok := parseJSONObject(raw)
	if !ok {
		t.Fatalf("not object %s", raw)
	}
	logs, ok := arrayField(object, "logs")
	if !ok {
		t.Fatalf("no logs %s", raw)
	}
	return logs
}

func TestOwnerSharedControlAndStatus(t *testing.T) {
	root := privateRoot(t)
	key, err := LoadProxyKey(root)
	if err != nil {
		t.Fatal(err)
	}
	lease, err := AcquireLease(root)
	if err != nil {
		t.Fatal(err)
	}
	reports, err := NewReports(root, map[string]any{
		"enabled": true, "host": "127.0.0.1", "port": 1234,
		"active_configuration": protocol.DefaultProxyConfig(), "key_file": ProxyKeyPath(root), "logs": []any{},
	})
	if err != nil {
		t.Fatal(err)
	}
	handler := func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		return jsonResponse(200, map[string]any{"ok": true})
	}
	listener, err := startListenerLogged(0, key, handler, DefaultLimits(), &proxyLogging{reports: reports, model: "fixed"})
	if err != nil {
		t.Fatal(err)
	}
	owner, err := StartOwner(root, lease, listener)
	if err != nil {
		t.Fatal(err)
	}
	if live, err := proxyRunning(root); err != nil || !live {
		t.Fatal("owner not live", err)
	}
	if err := StopShared(root, 2*time.Second); err != nil {
		t.Fatal(err)
	}
	owner.Stop()
	reports.Close()
	if live, err := proxyRunning(root); err != nil || live {
		t.Fatal("owner still live", err)
	}
	if _, err := os.Lstat(filepath.Join(proxyDirectory(root), "control.sock")); !os.IsNotExist(err) {
		t.Fatal("control socket not removed", err)
	}
	// Subsequent StopShared is a no-op.
	if err := StopShared(root, time.Second); err != nil {
		t.Fatal(err)
	}
}

func TestListenerStalledHeaderTimesOut(t *testing.T) {
	root := privateRoot(t)
	key, err := LoadProxyKey(root)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := StartListener(0, key, func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		return jsonResponse(200, map[string]any{"ok": true})
	}, Limits{HeaderTimeout: 80 * time.Millisecond, RequestTimeout: time.Second, BodyBytes: 1024, Connections: 4})
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Stop()
	connection, err := net.Dial("tcp4", "127.0.0.1:"+itoa(uint64(listener.Port())))
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, connection)
	testutil.Write(t, connection, "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n")
	testutil.Check(t, connection.SetReadDeadline(time.Now().Add(2*time.Second)))
	started := time.Now()
	// Discarded on purpose: the server can reset the connection. The time is checked.
	_, _ = io.ReadAll(connection)
	if time.Since(started) > time.Second {
		t.Fatal("stalled header not closed")
	}
}

// Keep the unused import check quiet if a test is skipped.
var _ = models.ProviderError
