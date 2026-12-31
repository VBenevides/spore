package models

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func codexRejection(t *testing.T, status int, reply string) error {
	t.Helper()
	p := routeProvider(t, Codex, "fixture", answer(t, status, reply).URL+"/")
	_, _, err := collect(t, p)
	if err == nil {
		t.Fatal("no error", reply)
	}
	return err
}

func TestRejectionsShowTheProviderText(t *testing.T) {
	const shown = "the provider's own explanation"
	for _, test := range []struct{ reply, want string }{
		{`{"error":{"message":"` + shown + `"}}`, `{"error":{"message":"` + shown + `"}}`},
		{"<html>\n  <b>" + shown + "</b>\n</html>", "<html> <b>" + shown + "</b> </html>"},
		// The sent key and terminal control characters never reach the screen.
		{"bad key fixture-key\x1b[31m\u202e now", "bad key [REDACTED] [31m now"},
		{"", "request rejected (empty response body)"},
		{strings.Repeat("x", 65536), strings.Repeat("x", providerTextBytes) + " [truncated]"},
	} {
		for _, status := range []int{400, 401} {
			err := codexRejection(t, status, test.reply)
			want := "provider failed: Codex subscription HTTP " + strconv.Itoa(status) + ": " + test.want
			if err.Error() != want {
				t.Errorf("got %.200q\nwant %.200q", err, want)
			}
			private(t, err, "fixture-key", "\x1b")
		}
	}
	for _, test := range []struct {
		status int
		reply  string
		kind   ErrorKind
	}{
		{400, `{"error":{"code":"context_length_exceeded","message":"` + shown + `"}}`, ContextLimit},
		{400, `{"detail":"prompt is too long: ` + shown + `"}`, ContextLimit},
		{429, shown, Quota},
	} {
		err := codexRejection(t, test.status, test.reply)
		var failure *Error
		if !errors.As(err, &failure) || failure.Kind != test.kind || !strings.Contains(err.Error(), shown) {
			t.Error(err)
		}
	}
}

func TestCodexKeepsOptionalToolParameters(t *testing.T) {
	sent := body(t, routeProvider(t, Codex, "fixture", ""), toolTurn())
	expect(t, sent, false, "tools", 0, "strict")
	expect(t, sent, false, "store")
	expect(t, sent, true, "stream")
	expect(t, sent, object_(t, string(toolTurn().Tools[0].Parameters)), "tools", 0, "parameters")
}

func TestStalledRejectionBodyHasADeadline(t *testing.T) {
	for _, cancelEarly := range []bool{true, false} {
		ctx, cancel := context.WithCancel(t.Context())
		release := make(chan struct{})
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if _, err := io.Copy(io.Discard, r.Body); err != nil {
				t.Error(err)
			}
			w.Header().Set("Content-Length", "100")
			w.WriteHeader(400)
			w.(http.Flusher).Flush()
			if cancelEarly {
				cancel()
			}
			<-release
		}))
		started := time.Now()
		_, err := routeProvider(t, Codex, "fixture", server.URL+"/").Stream(ctx, toolTurn(), make(chan Event, 16))
		close(release)
		server.Close()
		cancel()
		if time.Since(started) > 5*time.Second || err == nil ||
			cancelEarly && !errors.Is(err, ErrCancelled) ||
			!cancelEarly && !strings.Contains(err.Error(), "HTTP 400: request rejected (empty response body)") {
			t.Error(cancelEarly, err, time.Since(started))
		}
	}
}

type scriptedAnswer struct {
	status           int
	retryAfter, body string
}

// sequence plays one answer per request and counts the requests.
func sequence(t *testing.T, retries int, script ...scriptedAnswer) (*HTTPProvider, *atomic.Int32) {
	t.Helper()
	var count atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		next := script[min(int(count.Add(1))-1, len(script)-1)]
		if next.retryAfter != "" {
			w.Header().Set("Retry-After", next.retryAfter)
		}
		w.WriteHeader(next.status)
		testutil.Write(t, w, next.body)
	}))
	t.Cleanup(server.Close)
	p := routeProvider(t, OpenAI, "fixture", server.URL+"/stream")
	must(t, p.SetRetries(retries))
	return p, &count
}

const doneStream = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"

func TestRetryBudget(t *testing.T) {
	p, count := sequence(t, 2, scriptedAnswer{503, "", "untrusted"}, scriptedAnswer{502, "0", "bad"}, scriptedAnswer{200, "", doneStream})
	reply, _, err := collect(t, p)
	if err != nil || reply.Text != "done" || count.Load() != 3 {
		t.Error(reply, err, count.Load())
	}
	p, count = sequence(t, 2, scriptedAnswer{503, "", "private response"})
	_, _, err = collect(t, p)
	var failure *Error
	if !errors.As(err, &failure) || failure.Kind != RetryExhausted || failure.Attempts != 3 || failure.Source == nil || count.Load() != 3 {
		t.Fatal(err, count.Load())
	}
	if !strings.Contains(err.Error(), "HTTP 503: private response") {
		t.Error(err)
	}
	for _, script := range []scriptedAnswer{
		{401, "", "unauthorized"}, {429, "0", "limited"}, {429, "120", "limited"},
		{503, "Wed, 21 Oct 2030 07:28:00 GMT", "unavailable"},
		{200, "", "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"},
	} {
		p, count := sequence(t, 2, script)
		if _, _, err := collect(t, p); err == nil || count.Load() != 1 {
			t.Error(script, err, count.Load())
		}
	}
	// The default transport does not retry.
	p, count = sequence(t, 0, scriptedAnswer{503, "", "failure"})
	_, _, err = collect(t, p)
	if !errors.As(err, &failure) || failure.Kind == RetryExhausted || count.Load() != 1 {
		t.Error(err, count.Load())
	}
}

func TestCancellationStopsTheBackoff(t *testing.T) {
	p, count := sequence(t, 2, scriptedAnswer{503, "2", "wait"})
	ctx, cancel := context.WithCancel(t.Context())
	go func() {
		for count.Load() == 0 {
			time.Sleep(time.Millisecond)
		}
		cancel()
	}()
	started := time.Now()
	if _, err := p.Stream(ctx, ask(), make(chan Event, 16)); !errors.Is(err, ErrCancelled) || time.Since(started) > time.Second {
		t.Error(err, time.Since(started))
	}
}

func TestTruncatedChatToolCalls(t *testing.T) {
	call := func(arguments string) string {
		return `data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read","arguments":"` + arguments + `"}}]}}]}` +
			"\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n"
	}
	p, count := sequence(t, 0, scriptedAnswer{200, "", call(`{\"path\":\"notes.txt\",\"content\":\"partial`)})
	_, _, err := collect(t, p)
	if err == nil || !strings.Contains(err.Error(), "model output was truncated while generating a tool call") || count.Load() != 1 {
		t.Fatal(err, count.Load())
	}
	private(t, err, "notes.txt", "partial", "incomplete JSON")
	p, _ = sequence(t, 0, scriptedAnswer{200, "", call(`{\"path\":\"notes.txt\"}`)})
	reply, _, err := collect(t, p)
	if err != nil || !reply.Truncated || reply.ToolCalls[0].Name != "read" || arguments(t, reply)["path"] != "notes.txt" {
		t.Error(reply, err)
	}
}

func TestSubscriptionToolStreams(t *testing.T) {
	events := func(values ...string) string { return "data: " + strings.Join(values, "\r\n\r\ndata: ") + "\r\n\r\n" }
	claude := events(`{"type":"message_start","message":{"usage":{"input_tokens":5}}}`,
		`{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"one","name":"Read","input":{}}}`,
		`{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}`,
		`{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"README.md\"}"}}`,
		`{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":12}}`, `{"type":"message_stop"}`)
	reply, _, err := collect(t, routeProvider(t, Claude, "test", answer(t, 200, claude).URL+"/"))
	must(t, err)
	if reply.ToolCalls[0].Name != "read" || arguments(t, reply)["path"] != "README.md" || reply.Usage.OutputTokens != 12 {
		t.Error(reply)
	}
	const output = `[{"type":"function_call","call_id":"call","name":"read","arguments":"{\"path\":\"README.md\"}"}]`
	codex := events(`{"type":"response.completed","response":{"output":` + output + `,"usage":{"input_tokens":10,"output_tokens":2}}}`)
	reply, _, err = collect(t, routeProvider(t, Codex, "test", answer(t, 200, codex).URL+"/"))
	must(t, err)
	var got, want any
	must(t, json.Unmarshal(reply.ProviderData, &got), json.Unmarshal([]byte(output), &want))
	if len(reply.ToolCalls) != 1 || !reflect.DeepEqual(got, want) {
		t.Error(reply.ToolCalls, string(reply.ProviderData))
	}
}

func TestUsageDecodingAndEncoding(t *testing.T) {
	var usage Usage
	must(t, json.Unmarshal([]byte(`{"input_tokens":12,"output_tokens":3}`), &usage))
	if usage != (Usage{InputTokens: 12, OutputTokens: 3}) {
		t.Error(usage)
	}
	full := Usage{InputTokens: 10, OutputTokens: 2, CacheReadTokens: 7, CacheWriteTokens: 5}
	data, err := json.Marshal(full)
	if err != nil || string(data) != `{"input_tokens":10,"output_tokens":2,"cache_read_tokens":7,"cache_write_tokens":5}` {
		t.Error(string(data), err)
	}
}

func TestVersionMatchesTheReleaseFile(t *testing.T) {
	data, err := os.ReadFile("../../VERSION")
	if err != nil || strings.TrimSpace(string(data)) != version {
		t.Error(version, string(data), err)
	}
}

// A file size limit of zero makes the write of a new credential file fail.
func TestFailedWriteKeepsTheCredentials(t *testing.T) {
	if path := os.Getenv("SPORE_TEST_WRITE_LIMIT"); path != "" {
		signal.Ignore(syscall.SIGXFSZ)
		var previous syscall.Rlimit
		must(t, syscall.Getrlimit(syscall.RLIMIT_FSIZE, &previous))
		must(t, syscall.Setrlimit(syscall.RLIMIT_FSIZE, &syscall.Rlimit{Max: previous.Max}))
		err := (CredentialStore{Path: path}).Put("claude", NewAPIKey("replacement-not-real"))
		// Restore writes before the test runner emits coverage metadata.
		must(t, syscall.Setrlimit(syscall.RLIMIT_FSIZE, &previous))
		if err == nil {
			t.Fatal("the write passed")
		}
		return
	}
	store := pool(t)
	must(t, store.Put("claude", NewAPIKey("previous-not-real")))
	child := exec.Command(os.Args[0], "-test.run=^TestFailedWriteKeepsTheCredentials$")
	child.Env = append(os.Environ(), "SPORE_TEST_WRITE_LIMIT="+store.Path)
	if output, err := child.CombinedOutput(); err != nil {
		t.Fatal(err, string(output))
	}
	credential, ok := snap(t, store).Get("claude")
	if !ok || credential.token() != "previous-not-real" {
		t.Error("the stored key changed")
	}
	temporary, err := filepath.Glob(filepath.Join(filepath.Dir(store.Path), ".credentials-*"))
	if err != nil || len(temporary) != 0 {
		t.Error("failed write left credential temporary files", temporary, err)
	}
}

func catalogEntry(provider, id, api string) map[string]any {
	return map[string]any{"id": id, "name": "Model " + id, "type": "chat", "provider": provider, "api": api,
		"baseUrl": "https://ignored.example/v1", "reasoning": true, "input": []any{"text"},
		"cost": map[string]any{"input": 1, "output": 2}, "contextWindow": 400_000, "maxTokens": 64_000,
		"thinkingLevelMap": map[string]any{"off": nil, "low": "low", "high": "high", "xhigh": "xhigh"}}
}

var (
	openAISource    = CatalogSources[2]
	anthropicSource = CatalogSources[1]
	goSource        = CatalogSources[3]
)

func parseList(t *testing.T, source CatalogSource, value any) ([]CatalogModel, error) {
	t.Helper()
	data, err := json.Marshal(value)
	must(t, err)
	return ParseCatalog(source, data)
}

func TestCatalogListShapes(t *testing.T) {
	chat, image := catalogEntry("openai", "shape-a", "openai-responses"), catalogEntry("openai", "shape-image", "openai-responses")
	image["type"] = "image"
	for _, list := range []any{[]any{chat, image}, map[string]any{"models": []any{chat, image}},
		map[string]any{"chat:shape-a": chat, "chat:shape-image": image}} {
		models, err := parseList(t, openAISource, list)
		if err != nil || len(models) != 1 {
			t.Fatal(models, err)
		}
		m := models[0]
		off, mapped := m.ThinkingLevelMap["off"]
		if m.ID != "shape-a" || m.Provider != OpenAI || m.API != "openai-responses" || m.ContextTokens != 400_000 ||
			m.OutputTokens != 64_000 || !m.Reasoning || !mapped || off != nil ||
			!slices.Equal(ReasoningLevels(m), []string{"minimal", "low", "medium", "high", "xhigh"}) {
			t.Error(m, ReasoningLevels(m))
		}
	}
	models, err := parseList(t, anthropicSource, []any{catalogEntry("anthropic", "feeds-a", "anthropic-messages")})
	if err != nil || len(models) != 2 || models[0].Provider != Claude || models[1].Provider != Anthropic {
		t.Error(models, err)
	}
	list := []any{}
	for i, api := range []string{"anthropic-messages", "google-generative-ai", "openai-completions", "openai-responses", "typesafe-system-one"} {
		list = append(list, catalogEntry("opencode-go", "go-"+strconv.Itoa(i), api))
	}
	models, err = parseList(t, goSource, list)
	if err != nil || len(models) != 4 || slices.ContainsFunc(models, func(m CatalogModel) bool { return m.API != "openai-chat" }) {
		t.Error(models, err)
	}
}

func TestCatalogDropsUnsafeEntriesAndRejectsBadLists(t *testing.T) {
	good := catalogEntry("openai", "unsafe-good", "openai-responses")
	for name, change := range map[string]map[string]any{
		"provider": {"provider": "other"}, "transport": {"api": "unknown"}, "context type": {"contextWindow": "400000"},
		"context floor": {"contextWindow": 10}, "context ceiling": {"contextWindow": 20_000_000}, "output zero": {"maxTokens": 0},
		"output above context": {"maxTokens": 500_000}, "control name": {"name": "bad\x1b[2Jname"}, "empty name": {"name": ""},
		"long name": {"name": strings.Repeat("n", 129)}, "space in id": {"id": "has space"}, "quote in id": {"id": `has"quote`},
		"reasoning type": {"reasoning": "yes"}, "level value": {"thinkingLevelMap": map[string]any{"low": 7}},
		"long level":  {"thinkingLevelMap": map[string]any{"low": strings.Repeat("x", 65)}},
		"compat type": {"compat": map[string]any{"forceAdaptiveThinking": "yes"}},
	} {
		bad := catalogEntry("openai", "unsafe-a", "openai-responses")
		for key, value := range change {
			bad[key] = value
		}
		models, err := parseList(t, openAISource, []any{bad, good})
		if err != nil || len(models) != 1 || models[0].ID != "unsafe-good" {
			t.Error(name, models, err)
		}
	}
	many := []any{}
	for i := range maxCatalogEntries + 1 {
		many = append(many, catalogEntry("openai", "many-"+strconv.Itoa(i), "openai-responses"))
	}
	for _, list := range []any{[]any{}, map[string]any{}, "text", 7, []any{map[string]any{"type": "image"}},
		map[string]any{"chat:other": catalogEntry("openai", "keyed-a", "openai-responses")}, many} {
		if _, err := parseList(t, openAISource, list); err == nil {
			t.Errorf("accepted %.60v", list)
		}
	}
	if _, err := ParseCatalog(openAISource, []byte("not json")); err == nil {
		t.Error("accepted text")
	}
	second := catalogEntry("openai", "dup-a", "openai-responses")
	second["contextWindow"] = 8192
	models, err := parseList(t, openAISource, []any{catalogEntry("openai", "dup-a", "openai-responses"), second})
	if err != nil || len(models) != 1 || models[0].ContextTokens != 400_000 {
		t.Error(models, err)
	}
}

func extraModel(t *testing.T, id string) CatalogModel {
	t.Helper()
	models, err := parseList(t, openAISource, []any{catalogEntry("openai", id, "openai-responses")})
	must(t, err)
	return models[0]
}

func TestCatalogAdditions(t *testing.T) {
	ExtendCatalog([]CatalogModel{extraModel(t, "extend-a")})
	found, ok := FindModel(OpenAI, "extend-a")
	limits, known := ModelLimits(OpenAI, "extend-a")
	named := func(m CatalogModel) bool { return m.ID == "extend-a" }
	if !ok || !known || found.ContextTokens != 400_000 || limits != (Limits{400_000, 64_000, "openai-responses"}) ||
		!slices.ContainsFunc(AllModels(), named) || !slices.ContainsFunc(ExtraModels(), named) || IsBundledModel(OpenAI, "extend-a") {
		t.Error(found, limits)
	}
	if _, ok := FindModel(Codex, "extend-a"); ok {
		t.Error("another route sees the model")
	}
	provider := routeProvider(t, OpenAI, "extend-a", "")
	if provider.Model().ContextTokens != 400_000 || provider.Model().OutputTokens != 64_000 || len(provider.ReasoningLevels()) != 5 {
		t.Error(provider.Model(), provider.ReasoningLevels())
	}
	bundledModel := bundled()[slices.IndexFunc(bundled(), func(m CatalogModel) bool { return m.Provider == OpenAI })]
	clash := extraModel(t, "clash-a")
	clash.ID, clash.ContextTokens = bundledModel.ID, 2_000_000
	if got, _ := FindModel(OpenAI, bundledModel.ID); ExtendCatalog([]CatalogModel{clash}) != 0 || got.ContextTokens != bundledModel.ContextTokens {
		t.Error("the bundle lost")
	}
	ExtendCatalog([]CatalogModel{extraModel(t, "repeat-a")})
	if ExtendCatalog([]CatalogModel{extraModel(t, "repeat-a")}) != 0 {
		t.Error("a repeat was added")
	}
	invalid := []CatalogModel{}
	for i, change := range []func(*CatalogModel){
		func(m *CatalogModel) { m.API = "anthropic-messages" },
		func(m *CatalogModel) { m.OutputTokens = m.ContextTokens + 1 },
		func(m *CatalogModel) { m.ContextTokens, m.OutputTokens = 50_000_000, 1000 },
		func(m *CatalogModel) { m.Provider = Codex },
		func(m *CatalogModel) { m.Provider = Compatible },
		func(m *CatalogModel) { m.Name = "line\nbreak" },
		func(m *CatalogModel) { m.ThinkingLevelMap = map[string]*string{"ultra": nil} },
	} {
		m := extraModel(t, fmt.Sprintf("invalid-%d", i))
		change(&m)
		invalid = append(invalid, m)
	}
	if ExtendCatalog(invalid) != 0 {
		t.Error("an invalid model was added")
	}
}

// The limit fills the store of the process, so a child process runs it.
func TestCatalogAdditionLimit(t *testing.T) {
	if os.Getenv("SPORE_TEST_CATALOG_CAP") == "" {
		child := exec.Command(os.Args[0], "-test.run=^TestCatalogAdditionLimit$")
		child.Env = append(os.Environ(), "SPORE_TEST_CATALOG_CAP=1")
		if output, err := child.CombinedOutput(); err != nil {
			t.Fatal(err, string(output))
		}
		return
	}
	base, size := extraModel(t, "cap"), len(bundled())
	list := []CatalogModel{}
	for i := range MaxExtraModels + 10 {
		m := base
		m.ID = "cap-" + strconv.Itoa(i)
		list = append(list, m)
	}
	added := ExtendCatalog(list)
	_, first := FindModel(OpenAI, "cap-0")
	_, last := FindModel(OpenAI, "cap-"+strconv.Itoa(MaxExtraModels))
	if added != MaxExtraModels || len(ExtraModels()) != MaxExtraModels || ExtendCatalog(list[len(list)-1:]) != 0 ||
		!first || last || len(bundled()) != size || len(AllModels()) != size+MaxExtraModels {
		t.Error(added, len(ExtraModels()), first, last)
	}
}

func TestCatalogRequests(t *testing.T) {
	list, err := json.Marshal([]any{catalogEntry("openai", "fetch-a", "openai-responses")})
	must(t, err)
	headers := []http.Header{}
	paths := []string{}
	replies := []struct {
		status     int
		etag, body string
	}{
		{200, `W/"v1"`, string(list)}, {304, "", ""}, {304, "", ""}, {500, "", "{}"},
		{200, "", strings.Repeat("x", maxCatalogBytes+1)}, {200, "", "[]"}, {200, "", "not json"},
		{200, strings.Repeat("a", 300), string(list)},
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		next := replies[len(headers)]
		headers, paths = append(headers, r.Header.Clone()), append(paths, r.URL.Path)
		if next.etag != "" {
			w.Header().Set("ETag", next.etag)
		}
		w.WriteHeader(next.status)
		testutil.Write(t, w, next.body)
	}))
	defer server.Close()
	base := server.URL + "/api/models/providers"
	get := func(etag string) (CatalogFetch, error) { return FetchCatalog(t.Context(), base, openAISource, etag) }
	first, err := get("")
	if err != nil || first.NotModified || first.ETag != `W/"v1"` || first.Models[0].ID != "fetch-a" {
		t.Fatal(first, err)
	}
	if second, err := get(first.ETag); err != nil || !second.NotModified {
		t.Error(second, err)
	}
	// Not modified without a sent tag, a rejection, and unusable bodies fail.
	for i := range 5 {
		if _, err := get(""); err == nil {
			t.Error("accepted answer", i)
		}
	}
	// An unusable tag is not sent and not stored.
	if last, err := get("bad\x01tag"); err != nil || last.ETag != "" {
		t.Error(last.ETag, err)
	}
	if paths[0] != "/api/models/providers/openai" || headers[0].Get("If-None-Match") != "" ||
		headers[1].Get("If-None-Match") != `W/"v1"` || headers[7].Get("If-None-Match") != "" {
		t.Error(paths[0], headers)
	}
	for _, sent := range headers {
		if !strings.HasPrefix(sent.Get("User-Agent"), "spore/") || sent.Get("Authorization") != "" || sent.Get("x-api-key") != "" {
			t.Error(sent)
		}
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := FetchCatalog(ctx, base, openAISource, ""); err == nil {
		t.Error("a cancelled request passed")
	}
	for _, remote := range []string{"http://example.com/api", "https://user:pw@example.com/api"} {
		if _, err := FetchCatalog(t.Context(), remote, openAISource, ""); err == nil {
			t.Error("accepted", remote)
		}
	}
}

func rendered() Reply {
	return Reply{Text: "Hello world", ToolCalls: []ToolCall{{ID: "call_1", Name: "exec", Arguments: []byte(`{"command":"true"}`)}},
		Usage: Usage{InputTokens: 10, OutputTokens: 3, CacheReadTokens: 2, CacheWriteTokens: 1}}
}

func shape(t *testing.T, wire Wire, reply Reply) map[string]any {
	t.Helper()
	data, err := json.Marshal(RenderReply(wire, reply, "model-1", "id_1", 7))
	must(t, err)
	return object_(t, string(data))
}

func TestRenderedShapes(t *testing.T) {
	chat := shape(t, ChatWire, rendered())
	expect(t, chat, "chat.completion", "object")
	expect(t, chat, "Hello world", "choices", 0, "message", "content")
	expect(t, chat, "tool_calls", "choices", 0, "finish_reason")
	expect(t, chat, "call_1", "choices", 0, "message", "tool_calls", 0, "id")
	expect(t, chat, 13.0, "usage", "prompt_tokens")
	expect(t, chat, 2.0, "usage", "prompt_tokens_details", "cached_tokens")
	responses := shape(t, ResponsesWire, rendered())
	expect(t, responses, "response", "object")
	expect(t, responses, "completed", "status")
	expect(t, responses, "Hello world", "output", 0, "content", 0, "text")
	expect(t, responses, "call_1", "output", 1, "call_id")
	expect(t, responses, 13.0, "usage", "input_tokens")
	expect(t, responses, 3.0, "usage", "output_tokens")
	messages := shape(t, MessagesWire, rendered())
	expect(t, messages, "message", "type")
	expect(t, messages, "Hello world", "content", 0, "text")
	expect(t, messages, "tool_use", "content", 1, "type")
	expect(t, messages, "tool_use", "stop_reason")
	expect(t, messages, 10.0, "usage", "input_tokens")
	expect(t, messages, 2.0, "usage", "cache_read_input_tokens")

	empty := rendered()
	empty.Text = ""
	expect(t, shape(t, ChatWire, empty), nil, "choices", 0, "message", "content")
	expect(t, shape(t, MessagesWire, empty), "tool_use", "content", 0, "type")
	cut := rendered()
	cut.Truncated = true
	expect(t, shape(t, ResponsesWire, cut), "incomplete", "status")
	expect(t, shape(t, ResponsesWire, cut), "max_output_tokens", "incomplete_details", "reason")
	expect(t, shape(t, ChatWire, cut), "length", "choices", 0, "finish_reason")
	expect(t, shape(t, MessagesWire, cut), "max_tokens", "stop_reason")
}

func TestRenderedStreams(t *testing.T) {
	for _, test := range []struct {
		wire   Wire
		usage  bool
		parts  []string
		suffix string
	}{
		{ChatWire, true, []string{"chat.completion.chunk", "Hello", "tool_calls", `"usage"`}, "data: [DONE]"},
		{ResponsesWire, false, []string{"event: response.created", "event: response.output_text.delta",
			"event: response.function_call_arguments.done", "event: response.completed"}, "}"},
		{MessagesWire, false, []string{"event: message_start", "event: content_block_delta", `"type":"tool_use"`}, `data: {"type":"message_stop"}`},
	} {
		stream := NewReplyStream(test.wire, "id_1", "model-1", 7, test.usage)
		out := stream.Start()
		for _, delta := range []string{"Hello", " world"} {
			text, err := stream.Text(delta)
			must(t, err)
			out += text
		}
		end, err := stream.Finish(rendered())
		must(t, err)
		out += end
		for _, want := range test.parts {
			if !strings.Contains(out, want) {
				t.Error(test.wire, want, out)
			}
		}
		if !strings.HasSuffix(strings.TrimRight(out, "\n"), test.suffix) {
			t.Error(test.wire, out)
		}
	}
	stream := NewReplyStream(ChatWire, "id", "m", 0, false)
	_, err := stream.Text("Hello")
	must(t, err)
	changed := rendered()
	changed.Text = "Different"
	if _, err := stream.Finish(changed); err == nil || err.Error() != "Provider output changed during streaming" {
		t.Error(err)
	}
	if _, err := NewReplyStream(ChatWire, "id", "m", 0, false).Text(strings.Repeat("x", maxRenderedBytes+1)); err == nil ||
		err.Error() != "Provider output exceeds the size limit" {
		t.Error(err)
	}
	chat := NewReplyStream(ChatWire, "id", "m", 0, false).Error("failed")
	if !strings.HasPrefix(chat, "data: {") || !strings.Contains(chat, `"type":"error"`) ||
		!strings.HasPrefix(NewReplyStream(MessagesWire, "id", "m", 0, false).Error("failed"), "event: error") {
		t.Error(chat)
	}
}

func TestScriptOrderAndCancellation(t *testing.T) {
	provider := NewScripted([]Step{{Reply: Reply{Text: "hello"}, Deltas: []string{"he", "llo"}}})
	if provider.AssertFinished() == nil {
		t.Error("an unused script")
	}
	events := make(chan Event, 8)
	reply, err := provider.Stream(t.Context(), Request{}, events)
	_, first := (<-events).(FirstResponseEvent)
	delta, ok := (<-events).(TextDeltaEvent)
	if err != nil || reply.Text != "hello" || !first || !ok || delta.Text != "he" || provider.AssertFinished() != nil {
		t.Error(reply, err, first, delta)
	}
	if _, err := provider.Stream(t.Context(), Request{}, events); err == nil || len(provider.Requests()) != 2 {
		t.Error(err, len(provider.Requests()))
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	started := time.Now()
	if _, err := NewScripted([]Step{{DelayMS: 60_000}}).Stream(ctx, Request{}, events); !errors.Is(err, ErrCancelled) ||
		time.Since(started) > time.Second {
		t.Error(err)
	}
}
