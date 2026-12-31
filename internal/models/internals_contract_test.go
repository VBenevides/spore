package models

import (
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"testing/synctest"
	"time"
)

var effortLadder = []string{"none", "minimal", "low", "medium", "high"}

func TestBundledCatalogsAreCompleteAndDistinct(t *testing.T) {
	count := map[Kind]int{}
	seen := map[string]bool{}
	for _, m := range bundled() {
		count[m.Provider]++
		key := string(m.Provider) + "/" + m.ID
		if seen[key] || m.ContextTokens < 1024 || m.OutputTokens == 0 {
			t.Error("bad entry", key)
		}
		seen[key] = true
		if !ValidCatalogModel(m) {
			t.Error("the entry fails the runtime checks", key)
		}
	}
	for _, kind := range []Kind{Codex, Claude, Anthropic, OpenAI, OpenCodeGo, CommandCode, CommandCodeSub} {
		if count[kind] <= 4 {
			t.Error("provider catalog cannot be a single default", kind, count[kind])
		}
	}
	if len(bundled()) < 242+116 || count[OpenCodeGo] < 33 || count[CommandCode] < 116 || count[CommandCodeSub] != count[CommandCode] {
		t.Error(len(bundled()), count)
	}
	for _, want := range []struct {
		kind Kind
		id   string
	}{{Codex, "gpt-6.2-sol"}, {Claude, "claude-opus-4-6"}, {Claude, "claude-haiku-4-5"}, {OpenAI, "gpt-4.1-mini"},
		{OpenCodeGo, "deepseek-v4.1-flash"}, {CommandCode, "gpt-6-sol"}, {CommandCode, "claude-sonnet-5"},
		{CommandCodeSub, "deepseek/deepseek-v4.1-flash"}, {OpenCodeGo, "kimi-k2.7-code"}} {
		if _, ok := FindModel(want.kind, want.id); !ok {
			t.Error("missing", want)
		}
	}
	if _, ok := FindModel(Codex, "gpt-4.1-mini"); ok {
		t.Error("an API model is in the subscription route")
	}
	for id, want := range map[string]Limits{
		"deepseek-v4.1-flash": {1_000_000, 384_000, "openai-chat"}, "hy4-flash": {1_048_576, 65_536, "openai-chat"},
	} {
		if got, ok := ModelLimits(OpenCodeGo, id); !ok || got != want {
			t.Error(id, got)
		}
	}
	if _, ok := ModelLimits(OpenCodeGo, "unknown-model"); ok {
		t.Error("unknown model has limits")
	}
	for _, id := range []string{"beam-contributor", "glm-5.4", "minimax-m4", "muse-ember-1.1-free", "step-5", "subq-savant-1.4-free"} {
		if m, ok := FindModel(OpenCodeGo, id); !ok || m.API != "openai-chat" {
			t.Error(id)
		}
	}
}

func TestCatalogReasoningLevelsMatchThePlans(t *testing.T) {
	for _, test := range []struct {
		kind Kind
		id   string
		want []string
	}{
		{OpenCodeGo, "glm-5.4", []string{"low", "high", "max"}},
		{OpenCodeGo, "minimax-m4", effortLadder},
		{OpenCodeGo, "deepseek-v4.1-flash", []string{"low", "medium", "high", "max"}},
		{CommandCode, "deepseek/deepseek-v4.1-flash", []string{"none", "low", "medium", "high", "max"}},
		{CommandCodeSub, "deepseek/deepseek-v4.1-flash", []string{"none", "low", "medium", "high", "max"}},
		{OpenCodeGo, "kimi-k2.7-code", effortLadder},
		{OpenCodeGo, "gpt-6-luna-decision", []string{}},
	} {
		m, ok := FindModel(test.kind, test.id)
		if got := ReasoningLevels(m); !ok || !slices.Equal(got, test.want) {
			t.Error(test.kind, test.id, got)
		}
	}
	for _, m := range bundled() {
		names := []string{}
		if plan, ok := PlanFromCatalog(m.Provider, m, false); ok {
			for _, effort := range plan.Supported {
				names = append(names, effort.String())
			}
		}
		if !slices.Equal(ReasoningLevels(m), names) {
			t.Error(m.ID, ReasoningLevels(m), names)
		}
	}
}

func TestDiscoveredPlansAreNeverClamped(t *testing.T) {
	plan := PlanFromDiscovery("local", []string{"low", "high", "unknown", "low"})
	if !slices.Equal(plan.Supported, []ReasoningEffort{EffortLow, EffortHigh}) || plan.Style != StyleChat {
		t.Error(plan)
	}
	if got := PlanFromDiscovery("local", nil).SupportedText(); got != strings.Join(effortLadder, ", ") {
		t.Error(got)
	}
	if PlanFromDiscovery("DeepSeek-V4", nil).Style != StyleDeepSeek {
		t.Error("deepseek is not detected")
	}
	p := routeProvider(t, OpenAI, "fixture", "")
	p.SetReasoningPlan(&plan)
	medium := EffortMedium
	if err := p.SetReasoning(&medium); err == nil || !strings.Contains(err.Error(), "supported: low, high") {
		t.Error(err)
	}
}

func models(t *testing.T, kind Kind, body string) []RemoteModel {
	t.Helper()
	list, err := parseModelList([]byte(body), kind)
	must(t, err)
	return list
}

func jsonText(t *testing.T, value any) string {
	t.Helper()
	data, err := json.Marshal(value, json.FormatNilSliceAsNull(false))
	must(t, err)
	return string(data)
}

func TestModelListImageSupportAndEfforts(t *testing.T) {
	list := models(t, Compatible, `{"data":[{"id":"text","architecture":{"input_modalities":["text"]}},
		{"id":"vision","architecture":{"input_modalities":["text","image"]}},{"id":"empty","architecture":{"input_modalities":[]}},
		{"id":"malformed","architecture":{"input_modalities":["text",null]}},{"id":"missing"}]}`)
	images := []any{}
	for _, m := range list {
		images = append(images, m.SupportsImages)
	}
	if got := jsonText(t, images); got != `[false,true,null,null,null]` {
		t.Error(got)
	}
	var old RemoteModel
	must(t, json.Unmarshal([]byte(`{"id":"old","created":null}`), &old))
	if old.SupportsImages != nil {
		t.Error("image support was invented")
	}

	list = models(t, Compatible, `{"data":[{"id":"local","supported_reasoning_efforts":["none","low","medium","high","xhigh","low","unknown",null]},
		{"id":"empty","supported_reasoning_efforts":[]},{"id":"invalid","supported_reasoning_efforts":"high"},{"id":"missing"}]}`)
	if got := jsonText(t, list[0].ReasoningEfforts); got != `["none","low","medium","high","xhigh"]` {
		t.Error(got)
	}
	for _, m := range list[1:] {
		if m.ReasoningEfforts != nil {
			t.Error(m.ID, *m.ReasoningEfforts)
		}
	}
}

func TestModelListIdentitiesAreSafeAndDistinct(t *testing.T) {
	list := models(t, OpenAI, `{"data":[{"id":"good-model"},{"id":"good-model"},{"id":"bad model"},{"id":""},{"id":7},{"id":"quo\"te"}]}`)
	if len(list) != 1 || list[0].ID != "good-model" {
		t.Error(list)
	}
	for _, body := range []string{`{"data":[]}`, `{"nope":1}`, `not json`, `{"data":[{"id":""}]}`} {
		if _, err := parseModelList([]byte(body), OpenAI); err == nil {
			t.Error("accepted", body)
		}
	}
}

func TestModelListMetadataIsBounded(t *testing.T) {
	m := models(t, OpenCodeGo, `{"data":[{"id":"deepseek-v4.1-flash","created":1700000000,"limit":{"context":1000000,"output":384000},
		"capabilities":{"reasoning":{"supported":true,"effort":["low","high","max","default","low",null,7,"medium","minimal","none","xhigh"]}},
		"api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}}}}]}`)[0]
	want := `{"id":"deepseek-v4.1-flash","created":1700000000,"context_tokens":1000000,"output_tokens":384000,"supports_images":null,` +
		`"reasoning_efforts":["low","high","max","medium","minimal","none","xhigh"],"reasoning_field":"reasoning_content"}`
	if got := jsonText(t, m); got != want {
		t.Error(got)
	}
	list := models(t, OpenCodeGo, `{"data":[{"id":"glm-5","limit":{"context":200000,"output":8192},
		"capabilities":{"reasoning":{"supported":false,"effort":["low"]}},"api":{"chat-completions":{"compatibility":{"reasoning_field":"bad field!"}}}},
		{"id":"tiny","limit":{"context":1023,"output":10000001}},{"id":"huge","limit":{"context":10000001,"output":0}},
		{"id":"boundary","limit":{"context":1024,"output":10000000}},{"id":"no-ladder","capabilities":{"reasoning":{"supported":true}}}]}`)
	limits := []any{}
	for _, m := range list {
		limits = append(limits, []any{m.ContextTokens, m.OutputTokens})
	}
	if got := jsonText(t, limits); got != `[[200000,8192],[null,null],[null,null],[1024,10000000],[null,null]]` {
		t.Error(got)
	}
	ladder := list[4].ReasoningEfforts
	if list[0].ReasoningEfforts != nil || list[0].ReasoningField != nil || ladder == nil || len(*ladder) != 0 || list[4].ReasoningField != nil {
		t.Error(jsonText(t, list))
	}
}

func TestModelListEndpoints(t *testing.T) {
	for _, test := range []struct {
		kind           Kind
		endpoint, want string
	}{
		{OpenAI, "http://127.0.0.1:9/v1/chat/completions", "http://127.0.0.1:9/v1/models"},
		{OpenCode, "", "https://opencode.ai/inference/v1/models"},
		{OpenCodeGo, "", "https://opencode.ai/inference/go/v1/models"},
	} {
		got, err := modelListURL(test.kind, test.endpoint)
		if err != nil || got.String() != test.want {
			t.Error(test.kind, got, err)
		}
	}
	if _, err := modelListURL(Anthropic, "http://example.com/v1/messages"); err == nil {
		t.Error("plain HTTP to a remote host was accepted")
	}
	if PublishesModelList(Codex) || PublishesModelList(Claude) {
		t.Error("a subscription route lists models")
	}
}

// rejected classifies one HTTP rejection with the given status and body.
func rejected(t *testing.T, status int, body string) *Error {
	t.Helper()
	p := routeProvider(t, OpenAI, "fixture", answer(t, status, body).URL+"/stream")
	_, _, err := collect(t, p)
	var failure *Error
	if !errors.As(err, &failure) {
		t.Fatal(status, body, err)
	}
	return failure
}

func TestRejectionStatusAndCodes(t *testing.T) {
	code := func(name string) string { return `{"error":{"code":"` + name + `"}}` }
	for _, status := range []int{402, 429} {
		if got := rejected(t, status, ""); got.Kind != Quota {
			t.Error(status, got)
		}
	}
	for _, status := range []int{400, 401, 403, 404, 500, 502, 503, 529} {
		if got := rejected(t, status, code("server_error")); got.Kind == Quota {
			t.Error(status, got)
		}
	}
	for _, name := range quotaCodes {
		if got := rejected(t, 400, code(name)); got.Kind != Quota {
			t.Error(name, got)
		}
	}
	for _, name := range []string{"invalid_request_error", "model_not_found", "rate_limit_exceeded", "quota"} {
		if got := rejected(t, 400, code(name)); got.Kind == Quota {
			t.Error(name, got)
		}
	}
	// A full context window is checked before the quota status.
	if got := rejected(t, 429, code("context_length_exceeded")); got.Kind != ContextLimit {
		t.Error(got)
	}
}

func TestStreamedErrorsKeepTheStatusAndThePayload(t *testing.T) {
	classify := func(body string) *Error {
		v, err := parseValue([]byte(body))
		must(t, err)
		var failure *Error
		if !errors.As(payloadRejection(v, Secret{}), &failure) {
			t.Fatal(body)
		}
		return failure
	}
	for _, code := range []string{"authentication_error", "permission_error", "rate_limit_error", "invalid_function_parameters",
		"invalid_json_schema", "unsupported_parameter", "model_not_found", "unsupported_model", "insufficient_quota",
		"quota_exceeded", "usage_limit_reached", "billing_hard_limit", "content_policy_violation", "content_filter", "safety_block"} {
		got := classify(`{"error":{"code":"` + code + `","message":"private-sensitive-text"}}`)
		// A streamed error never rotates an account.
		if got.CanRetry() || got.IsQuota() || !strings.Contains(got.Error(), "private-sensitive-text") {
			t.Error(code, got)
		}
	}
	for _, body := range []string{`{"error":{"code":500}}`, `{"error":{"code":502}}`, `{"error":{"code":503}}`, `{"error":{"code":504}}`,
		`{"error":{"code":529}}`, `{"error":{"type":"overloaded_error"}}`, `{"error":{"message":"Provider returned an error in payload"}}`} {
		if got := classify(body); !got.CanRetry() {
			t.Error(body, got)
		}
	}
	if got := classify(`{"error":{"code":"context_length_exceeded"}}`); got.Kind != ContextLimit {
		t.Error(got)
	}
}

func TestRetryGuidanceIsNeverShortened(t *testing.T) {
	header := http.Header{}
	if delay, ok := retryDelay(header, 0); !ok || delay != 100*time.Millisecond {
		t.Error(delay, ok)
	}
	header.Set("Retry-After", "2")
	if delay, ok := retryDelay(header, 0); !ok || delay != 2*time.Second {
		t.Error(delay, ok)
	}
	for _, value := range []string{"120", "Wed, 21 Oct 2030 07:28:00 GMT", "bad"} {
		header.Set("Retry-After", value)
		if _, ok := retryDelay(header, 0); ok {
			t.Error("retried", value)
		}
	}
	if err := exhausted(ErrCancelled, 2); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
}

// slowBody sends one chunk after each delay.
type slowBody struct {
	delay time.Duration
	err   error
}

func (s slowBody) Read(out []byte) (int, error) {
	time.Sleep(s.delay)
	if s.err != nil {
		return 0, s.err
	}
	return copy(out, "x"), nil
}

func TestEachChunkGetsAFreshIdleDeadline(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := routeProvider(t, OpenAI, "fixture", "")
		if p.idleTimeout != 2*time.Minute || requestTimeout != 30*time.Minute {
			t.Fatal(p.idleTimeout, requestTimeout)
		}
		x := p.newExchange(context.Background())
		defer x.cancel(nil)
		started := time.Now()
		buffer := make([]byte, 8)
		for range 4 {
			if n, err := x.read(slowBody{delay: 100 * time.Second}, buffer); n != 1 || err != nil {
				t.Fatal(n, err)
			}
		}
		if _, err := x.read(slowBody{err: io.EOF}, buffer); time.Since(started) != 400*time.Second || err != io.EOF {
			t.Error(time.Since(started), err)
		}
		var failure *Error
		if _, err := x.read(slowBody{err: errors.New("fixture")}, buffer); !errors.As(err, &failure) || failure.Kind != Transport {
			t.Error(err)
		}
		// A read that passes the deadline fails as idle. The context ends the body.
		if _, err := x.read(contextBody{x.ctx}, buffer); !errors.Is(err, ErrIdleTimeout) {
			t.Error(err)
		}
		parent, cancel := context.WithCancel(context.Background())
		other := p.newExchange(parent)
		defer other.cancel(nil)
		started = time.Now()
		time.AfterFunc(time.Second, cancel)
		if _, err := other.read(contextBody{other.ctx}, buffer); !errors.Is(err, ErrCancelled) || time.Since(started) != time.Second {
			t.Error(err, time.Since(started))
		}
	})
}

type contextBody struct{ ctx context.Context }

func (c contextBody) Read([]byte) (int, error) {
	<-c.ctx.Done()
	return 0, c.ctx.Err()
}

func TestIdleTimeoutClosesTheResponse(t *testing.T) {
	closed := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := io.Copy(io.Discard, r.Body); err != nil {
			t.Error(err)
		}
		if _, err := io.WriteString(w, "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"); err != nil {
			t.Error(err)
		}
		w.(http.Flusher).Flush()
		<-r.Context().Done()
		close(closed)
	}))
	defer server.Close()
	p := testProvider(t, server.URL)
	p.idleTimeout = 100 * time.Millisecond
	events := make(chan Event, 32)
	if _, err := p.Stream(t.Context(), ask(), events); !errors.Is(err, ErrIdleTimeout) {
		t.Fatal(err)
	}
	close(events)
	partial := false
	for event := range events {
		delta, ok := event.(TextDeltaEvent)
		partial = partial || ok && delta.Text == "partial"
	}
	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Error("the response stayed open")
	}
	if !partial {
		t.Error("no partial text")
	}
}
