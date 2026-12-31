package models

import (
	"encoding/json/v2"
	"net/http"
	"reflect"
	"strings"
	"testing"
)

func httpContractProvider(t *testing.T, kind Kind, model string) *HTTPProvider {
	t.Helper()
	provider, err := NewHTTPProvider(kind, model, NewSecret(""), "", "fixture-account")
	if err != nil {
		t.Fatal(err)
	}
	return provider
}

func httpContractRequest(maximum uint) Request {
	return Request{System: "fixture", Messages: []Message{UserMessage("hello")}, MaxOutputTokens: maximum}
}

func httpContractBody(t *testing.T, provider *HTTPProvider, request Request) map[string]any {
	t.Helper()
	data, err := provider.Payload(request)
	if err != nil {
		t.Fatal(err)
	}
	var body map[string]any
	if err := json.Unmarshal(data, &body); err != nil {
		t.Fatal(err)
	}
	return body
}

func selectContractEffort(t *testing.T, provider *HTTPProvider, effort ReasoningEffort) *HTTPProvider {
	t.Helper()
	if err := provider.SetReasoning(&effort); err != nil {
		t.Fatal(err)
	}
	return provider
}

func TestCompatibleEndpointRoutingAndOptionalAuth(t *testing.T) {
	kind, ok := ParseKind("openai-compatible")
	if !ok {
		t.Fatal("compatible kind is missing")
	}
	for _, endpoint := range []string{"", "http://example.com/v1"} {
		if _, err := NewHTTPProvider(kind, "local-model", NewSecret(""), endpoint, ""); err == nil {
			t.Error("missing or insecure remote endpoint accepted", endpoint)
		}
	}
	for _, endpoint := range []string{"http://127.0.0.1:8080", "http://127.0.0.1:8080/v1/", "http://127.0.0.1:8080/v1/chat/completions"} {
		for _, token := range []string{"", "test-key"} {
			provider, err := NewHTTPProvider(kind, "local-model", NewSecret(token), endpoint, "")
			if err != nil {
				t.Fatal(err)
			}
			if provider.endpoint.Path != "/v1/chat/completions" || httpContractBody(t, provider, httpContractRequest(64))["model"] != "local-model" {
				t.Error("compatible endpoint was routed incorrectly", endpoint)
			}
			headers := http.Header{}
			if err := provider.authorize(headers, httpContractRequest(64)); err != nil {
				t.Fatal(err)
			}
			want := ""
			if token != "" {
				want = "Bearer test-key"
			}
			if got := headers.Get("Authorization"); got != want {
				t.Error(got, want)
			}
		}
	}
}

func TestAnthropicCachesOnlySystemTailAndLatestContent(t *testing.T) {
	for _, kind := range []Kind{Anthropic, Claude} {
		provider := httpContractProvider(t, kind, "claude-sonnet-4-6")
		request := httpContractRequest(64)
		request.Messages = append(request.Messages, UserMessage("next"))
		body := httpContractBody(t, provider, request)
		system := body["system"].([]any)
		cache := map[string]any{"type": "ephemeral"}
		if !reflect.DeepEqual(system[len(system)-1].(map[string]any)["cache_control"], cache) || body["max_tokens"] != float64(64) || body["stream"] != true {
			t.Error(kind, body)
		}
		for _, item := range system[:len(system)-1] {
			if item.(map[string]any)["cache_control"] != nil {
				t.Error("non-tail system block was cached", kind)
			}
		}
		content := func(body map[string]any, index int) []any {
			return body["messages"].([]any)[index].(map[string]any)["content"].([]any)
		}
		if content(body, 0)[0].(map[string]any)["cache_control"] != nil || !reflect.DeepEqual(content(body, 1)[0].(map[string]any)["cache_control"], cache) {
			t.Error("wrong message received a cache marker", kind)
		}
		request.Messages = append(request.Messages, UserMessage("screen"))
		// The next request drops the screen, so the marker stays before it.
		request.Messages = append(request.Messages[:len(request.Messages)-1], UserMessage(ScreenNote))
		body = httpContractBody(t, provider, request)
		if !reflect.DeepEqual(content(body, 1)[0].(map[string]any)["cache_control"], cache) || content(body, 2)[0].(map[string]any)["cache_control"] != nil {
			t.Error("the screen message received the cache marker", kind)
		}
		request.Messages[len(request.Messages)-1] = UserMessage("")
		body = httpContractBody(t, provider, request)
		if len(content(body, 2)) != 0 || content(body, 1)[0].(map[string]any)["cache_control"] != nil {
			t.Error("empty latest message retained an old cache marker", kind)
		}
	}
}

func TestResponsesCatalogReasoningAndProviderLimits(t *testing.T) {
	provider := httpContractProvider(t, Codex, "gpt-6-luna")
	levels := []ReasoningEffort{EffortNone, EffortMinimal, EffortLow, EffortMedium, EffortHigh, EffortXHigh, EffortMax}
	if !reflect.DeepEqual(provider.ReasoningLevels(), levels) || provider.SetReasoning(nil) != nil {
		t.Fatal("catalog levels changed", provider.ReasoningLevels())
	}
	for i, wire := range []string{"none", "low", "low", "medium", "high", "xhigh", "max"} {
		body := httpContractBody(t, selectContractEffort(t, provider, levels[i]), httpContractRequest(64))
		if !reflect.DeepEqual(body["reasoning"], map[string]any{"effort": wire}) {
			t.Error(levels[i], body)
		}
	}
	for _, test := range []struct {
		model  string
		effort ReasoningEffort
		want   string
	}{
		{"gpt-5-pro", EffortMedium, "invalid model request: reasoning effort medium is unsupported for this model; supported: high"},
		{"gpt-4.1", EffortLow, "invalid model request: reasoning effort low is unsupported for this model; supported: "},
	} {
		provider := httpContractProvider(t, OpenAI, test.model)
		if err := provider.SetReasoning(&test.effort); err == nil || err.Error() != test.want {
			t.Error(test.model, err, test.want)
		}
	}
	pro := httpContractProvider(t, OpenAI, "gpt-5-pro")
	if !reflect.DeepEqual(pro.ReasoningLevels(), []ReasoningEffort{EffortHigh}) || httpContractBody(t, selectContractEffort(t, pro, EffortHigh), httpContractRequest(64))["reasoning"].(map[string]any)["effort"] != "high" {
		t.Error("high-only reasoning was clamped")
	}
	plain := httpContractProvider(t, OpenAI, "gpt-4.1")
	none := EffortNone
	if len(plain.ReasoningLevels()) != 0 || plain.SetReasoning(nil) != nil || plain.SetReasoning(&none) == nil {
		t.Error("unsupported reasoning was accepted")
	}
	for _, test := range []struct {
		kind            Kind
		model           string
		context, output uint
	}{
		{Anthropic, "claude-haiku-5-5", 0, 128000},
		{Codex, "gpt-5.6-luna", 272000, 128000},
		{Claude, "claude-sonnet-4-5", 200000, 64000},
		{OpenCodeGo, "unknown-model", 128000, 4096},
	} {
		model := httpContractProvider(t, test.kind, test.model).Model()
		if model.OutputTokens != test.output || test.context != 0 && model.ContextTokens != test.context {
			t.Error(test, model)
		}
	}
}

func TestAnthropicAdaptiveAndBudgetReasoning(t *testing.T) {
	provider := selectContractEffort(t, httpContractProvider(t, Anthropic, "claude-opus-4-6"), EffortMedium)
	body := httpContractBody(t, provider, httpContractRequest(100))
	if !reflect.DeepEqual(body["thinking"], map[string]any{"type": "adaptive", "display": "summarized"}) ||
		!reflect.DeepEqual(body["output_config"], map[string]any{"effort": "medium"}) || body["max_tokens"] != float64(100) {
		t.Error(body)
	}
	for i, budget := range []float64{1024, 2048, 8192, 16384} {
		provider := selectContractEffort(t, httpContractProvider(t, Anthropic, "claude-haiku-4-5"), []ReasoningEffort{EffortMinimal, EffortLow, EffortMedium, EffortHigh}[i])
		body := httpContractBody(t, provider, httpContractRequest(100))
		if !reflect.DeepEqual(body["thinking"], map[string]any{"type": "enabled", "budget_tokens": budget, "display": "summarized"}) || body["max_tokens"] != budget+100 {
			t.Error(budget, body)
		}
	}
	body = httpContractBody(t, httpContractProvider(t, Anthropic, "claude-haiku-4-5"), httpContractRequest(100))
	if body["thinking"] != nil || body["max_tokens"] != float64(100) {
		t.Error("unselected reasoning added a budget", body)
	}
}

func TestDiscoveredReasoningPlansAndSummaryDisable(t *testing.T) {
	for _, deepseek := range []bool{false, true} {
		kind, model, efforts := OpenCode, "fixture-chat", []string{"low", "high"}
		if deepseek {
			kind, model, efforts = OpenCodeGo, "deepseek-v4.1-flash", []string{"low", "high", "max"}
		}
		provider := httpContractProvider(t, kind, model)
		plan := PlanFromDiscovery(model, efforts)
		provider.SetReasoningPlan(&plan)
		levels := []ReasoningEffort{EffortLow, EffortHigh}
		if deepseek {
			levels = append(levels, EffortMax)
		}
		if !reflect.DeepEqual(provider.ReasoningLevels(), levels) {
			t.Error("discovered levels were clamped", provider.ReasoningLevels(), levels)
		}
		body := httpContractBody(t, provider, httpContractRequest(64))
		if body["thinking"] != nil || body["reasoning_effort"] != nil {
			t.Error("unselected discovery plan added reasoning", body)
		}
		selectContractEffort(t, provider, EffortHigh)
		body = httpContractBody(t, provider, httpContractRequest(64))
		if body["reasoning_effort"] != "high" || deepseek && !reflect.DeepEqual(body["thinking"], map[string]any{"type": "enabled"}) || !deepseek && body["thinking"] != nil {
			t.Error(body)
		}
		if deepseek {
			none, medium := EffortNone, EffortMedium
			if provider.SetReasoning(&none) == nil {
				t.Error("discovery plan accepted unsupported off level")
			}
			if err := provider.SetReasoning(&medium); err == nil || err.Error() != "invalid model request: reasoning effort medium is unsupported for this model; supported: low, high, max" {
				t.Error(err)
			}
			selectContractEffort(t, provider, EffortLow)
			body = httpContractBody(t, provider, httpContractRequest(64))
			if body["reasoning_effort"] != "low" || !reflect.DeepEqual(body["thinking"], map[string]any{"type": "enabled"}) {
				t.Error(body)
			}
			selectContractEffort(t, provider, EffortMax)
		}
		body = httpContractBody(t, provider.WithoutReasoning().(*HTTPProvider), httpContractRequest(16384))
		if deepseek && (!reflect.DeepEqual(body["thinking"], map[string]any{"type": "disabled"}) || body["reasoning_effort"] != nil) ||
			!deepseek && (body["thinking"] != nil || body["reasoning_effort"] != "none") {
			t.Error("summary inherited selected reasoning", body)
		}
		if deepseek {
			plan := PlanFromDiscovery(model, []string{"low", "medium", "high", "max"})
			provider.SetReasoningPlan(&plan)
			body := httpContractBody(t, selectContractEffort(t, provider, EffortMedium), httpContractRequest(64))
			if body["reasoning_effort"] != "medium" || !reflect.DeepEqual(body["thinking"], map[string]any{"type": "enabled"}) {
				t.Error("advertised medium was rejected", body)
			}
		}
	}
}

func TestReasoningEffortNamesRoundTripAndRejectUnknown(t *testing.T) {
	for i, name := range []string{"none", "minimal", "low", "medium", "high", "xhigh", "max"} {
		effort := ReasoningEffort(i)
		data, err := json.Marshal(effort)
		var restored ReasoningEffort
		if err != nil || string(data) != `"`+name+`"` || json.Unmarshal(data, &restored) != nil || restored != effort {
			t.Error(effort, string(data), err)
		}
	}
	for _, invalid := range []string{`"unlimited"`, `"x_high"`, `"none"extra`} {
		var effort ReasoningEffort
		if err := json.Unmarshal([]byte(invalid), &effort); err == nil {
			t.Error("unknown reasoning level accepted", invalid)
		}
	}
}

func TestStableSubscriptionSessionsAndCheckpointCache(t *testing.T) {
	request := func(first, second, third string) Request {
		r := httpContractRequest(64)
		r.Messages = []Message{UserMessage(first), UserMessage(second), UserMessage(third)}
		return r
	}
	provider := httpContractProvider(t, OpenCodeGo, "kimi-k3")
	first := provider.sessionID(request("one", "two", "three"))
	if !strings.HasPrefix(first, "spore-") || first != provider.sessionID(request("one", "two", "different")) ||
		first == provider.sessionID(request("one", "changed", "three")) || first == httpContractProvider(t, OpenCodeGo, "other-model").sessionID(request("one", "two", "three")) {
		t.Error("session identity ignored model or leading messages")
	}
	for _, kind := range []Kind{Codex, OpenAI} {
		routing := &CacheRoute{}
		build := func() *HTTPProvider {
			provider := httpContractProvider(t, kind, "gpt-6-luna")
			provider.CacheRouting = routing
			return provider
		}
		initial := build()
		original := httpContractRequest(64)
		original.Messages = []Message{UserMessage("original prompt"), {Role: "assistant", Text: "answer"}}
		body := httpContractBody(t, initial, original)
		key, ok := body["prompt_cache_key"].(string)
		if !ok || key != initial.sessionID(original) || !strings.HasPrefix(key, "spore-") {
			t.Fatal("missing cache routing key", body)
		}
		compacted := httpContractRequest(64)
		compacted.Messages = []Message{{Role: "assistant", Text: "checkpoint summary"}, UserMessage("next")}
		rebuilt := build()
		if initial.sessionID(original) == initial.sessionID(compacted) || httpContractBody(t, initial, compacted)["prompt_cache_key"] != key || httpContractBody(t, rebuilt, compacted)["prompt_cache_key"] != key {
			t.Error("checkpoint or provider reconstruction changed cache affinity", kind)
		}
		if kind == Codex {
			headers := http.Header{}
			if err := rebuilt.authorize(headers, compacted); err != nil || headers.Get("session_id") != key || headers.Get("chatgpt-account-id") != "fixture-account" || headers.Get("originator") != "pi" {
				t.Error(err, headers)
			}
		} else if initial.chatPayload(original)["prompt_cache_key"] != key || rebuilt.chatPayload(compacted)["prompt_cache_key"] != key {
			t.Error("chat reconstruction changed cache affinity")
		}
	}
}

func TestOpenCodePayloadUsesMaxTokensAndOmitsEmptyTools(t *testing.T) {
	for _, kind := range []Kind{OpenCode, OpenCodeGo} {
		body := httpContractBody(t, httpContractProvider(t, kind, "kimi-k3"), httpContractRequest(64))
		if body["max_tokens"] != float64(64) || body["max_completion_tokens"] != nil || body["tools"] != nil || body["stream_options"] != nil {
			t.Error(kind, body)
		}
	}
	provider, err := NewHTTPProvider(OpenAI, "gpt-5", NewSecret(""), "https://example.com/v1/chat/completions", "")
	if err != nil {
		t.Fatal(err)
	}
	body := httpContractBody(t, provider, httpContractRequest(64))
	if _, ok := body["tools"].([]any); !ok || body["max_completion_tokens"] != float64(64) {
		t.Error(body)
	}
}
