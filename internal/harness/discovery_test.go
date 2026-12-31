package harness

import (
	"context"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func writeDiscoveryCache(t *testing.T, state string, body string) {
	t.Helper()
	if err := os.WriteFile(filepath.Join(state, "model-discovery.json"), []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestDiscoveryCacheReadsValidRoutesAndIgnoresDamage(t *testing.T) {
	state := t.TempDir()
	writeDiscoveryCache(t, state, `{"version":2,"routes":{
		"opencode-go":{"fetched_at":100,"models":[
			{"id":"hy4-flash","created":null,"context_tokens":200000,"output_tokens":32000,"supports_images":null,"reasoning_efforts":["low","high"],"reasoning_field":null},
			{"id":"deepseek-v4-pro","created":null,"context_tokens":null,"output_tokens":null,"supports_images":null,"reasoning_efforts":null,"reasoning_field":null},
			{"id":"plain","created":null,"context_tokens":5000,"output_tokens":5000,"supports_images":null,"reasoning_efforts":[],"reasoning_field":null}
		]},
		"bad":{"fetched_at":1,"models":[],"extra":true},
		"opencode":{"fetched_at":2,"models":[{"id":"m","reasoning_efforts":["low"]}]}
	}}`)
	cache := LoadDiscovery(state)
	if len(cache.Routes) != 2 {
		t.Fatalf("routes = %d", len(cache.Routes))
	}
	if _, ok := cache.Routes["bad"]; ok {
		t.Fatal("entry with an unknown field was kept")
	}
	contextTokens, outputTokens, ok := DiscoveryLimits(models.OpenCodeGo, state, "hy4-flash")
	if !ok || contextTokens != 200000 || outputTokens != 32000 {
		t.Fatalf("limits = %d %d %v", contextTokens, outputTokens, ok)
	}
	if _, _, ok := DiscoveryLimits(models.OpenCodeGo, state, "deepseek-v4-pro"); ok {
		t.Fatal("missing limits were accepted")
	}
	if _, _, ok := DiscoveryLimits(models.OpenCodeGo, state, "plain"); ok {
		t.Fatal("context not greater than output was accepted")
	}
	if _, _, ok := DiscoveryLimits(models.OpenAI, state, "hy4-flash"); ok {
		t.Fatal("non OpenCode route had limits")
	}
	plan := ReasoningPlanFromCache(models.OpenCodeGo, state, "hy4-flash")
	if plan == nil || len(plan.Supported) != 2 || plan.Supported[0] != models.EffortLow || plan.Supported[1] != models.EffortHigh {
		t.Fatalf("plan = %+v", plan)
	}
	// A cached non-reasoning entry stays authoritative over reviewed overrides.
	if plan := ReasoningPlanFromCache(models.OpenCodeGo, state, "deepseek-v4-pro"); plan != nil {
		t.Fatalf("non-reasoning cached entry got plan %+v", plan)
	}
	// Reviewed overrides apply when the model is missing from the cache.
	reviewed := ReasoningPlanFromCache(models.OpenCodeGo, state, "deepseek-v4.1-flash")
	if reviewed == nil || len(reviewed.Supported) != 4 || reviewed.Supported[3] != models.EffortMax {
		t.Fatalf("reviewed plan = %+v", reviewed)
	}
	plain := ReasoningPlanFromCache(models.OpenCodeGo, state, "plain")
	if plain == nil || len(plain.Supported) != 5 || plain.Supported[0] != models.EffortNone {
		t.Fatalf("empty efforts plan = %+v", plain)
	}
	if plan := ReasoningPlanFromCache(models.OpenAI, state, "hy4-flash"); plan != nil {
		t.Fatal("non OpenCode route got a plan")
	}

	writeDiscoveryCache(t, state, `{"version":1,"routes":{}}`)
	if len(LoadDiscovery(state).Routes) != 0 {
		t.Fatal("old cache version was read")
	}
	writeDiscoveryCache(t, state, `{"version":2,"routes":{"opencode-go":{"fetched_at":1,"models":[{"context_tokens":1}]}}}`)
	if len(LoadDiscovery(state).Routes) != 0 {
		t.Fatal("model without id was kept")
	}
	writeDiscoveryCache(t, state, strings.Repeat("x", discoveryMaxFileBytes+1))
	if len(LoadDiscovery(state).Routes) != 0 {
		t.Fatal("oversize cache was read")
	}
}

func TestDiscoveryInvalidateKeepsModelsButMarksStale(t *testing.T) {
	state := t.TempDir()
	writeDiscoveryCache(t, state, `{"version":2,"routes":{"opencode-go":{"fetched_at":100,"models":[{"id":"m"}]}}}`)
	if err := InvalidateDiscovery(state, models.OpenCodeGo); err != nil {
		t.Fatal(err)
	}
	cache := LoadDiscovery(state)
	entry := cache.Routes["opencode-go"]
	if entry.FetchedAt != 0 || len(entry.Models) != 1 || entry.Models[0].ID != "m" {
		t.Fatalf("entry = %+v", entry)
	}
	info, err := os.Stat(filepath.Join(state, "model-discovery.json"))
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("cache mode = %v %v", info.Mode().Perm(), err)
	}
	if err := InvalidateDiscovery(state, models.OpenCodeGo); err != nil {
		t.Fatal(err)
	}
}

func TestCompatibleDiscoveryCachesAndBacksOff(t *testing.T) {
	var requests atomic.Int32
	var status atomic.Int32
	status.Store(500)
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		requests.Add(1)
		if request.URL.Path != "/v1/models" || request.Method != http.MethodGet {
			t.Errorf("request = %s %s", request.Method, request.URL.Path)
		}
		if status.Load() != 200 {
			http.Error(writer, "failed", http.StatusInternalServerError)
			return
		}
		writer.Header().Set("Content-Type", "application/json")
		_, _ = writer.Write([]byte(`{"data":[{"id":"deepseek-local","supported_reasoning_efforts":["none","low","high"]},{"id":"text","architecture":{"input_modalities":["text"]}}]}`))
	}))
	defer server.Close()
	state := t.TempDir()
	kind := models.Kind("oapi_" + strings.ToLower(strings.ReplaceAll(t.Name(), "/", "-")))
	if len(kind) > 32 {
		kind = models.Kind("oapi_disc1")
	}
	endpoint := server.URL + "/v1"
	plan := CompatibleReasoningPlan(kind, state, &endpoint, "deepseek-local")
	if plan != nil {
		t.Fatalf("failed fetch returned plan %+v", plan)
	}
	if requests.Load() != 1 {
		t.Fatalf("requests = %d", requests.Load())
	}
	// A failure is remembered for thirty seconds, so no second request is sent.
	if plan := CompatibleReasoningPlan(kind, state, &endpoint, "deepseek-local"); plan != nil {
		t.Fatalf("backoff returned plan %+v", plan)
	}
	if requests.Load() != 1 {
		t.Fatalf("backoff repeated the request: %d", requests.Load())
	}
	// Simulate the backoff window passing.
	compatibleDiscovery.mu.Lock()
	clear(compatibleDiscovery.failed)
	compatibleDiscovery.mu.Unlock()
	status.Store(200)
	plan = CompatibleReasoningPlan(kind, state, &endpoint, "deepseek-local")
	if plan == nil || plan.Style != models.StyleChat || len(plan.Supported) != 3 {
		t.Fatalf("plan = %+v", plan)
	}
	if requests.Load() != 2 {
		t.Fatalf("requests = %d", requests.Load())
	}
	// The compatible list lives in memory and survives a closed server.
	server.Close()
	plan = CompatibleReasoningPlan(kind, state, &endpoint, "deepseek-local")
	if plan == nil || len(plan.Supported) != 3 {
		t.Fatalf("cached plan = %+v", plan)
	}
	if requests.Load() != 2 {
		t.Fatalf("cached lookup fetched again: %d", requests.Load())
	}
	if plan := CachedCompatibleReasoningPlan(kind, state, &endpoint, "text"); plan != nil {
		t.Fatalf("non-reasoning model got plan %+v", plan)
	}
	if _, err := os.Stat(filepath.Join(state, "model-discovery.json")); !os.IsNotExist(err) {
		t.Fatalf("compatible cache touched disk: %v", err)
	}
}

func TestCompatibleDiscoveryListAndSelect(t *testing.T) {
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		requests.Add(1)
		writer.Header().Set("Content-Type", "application/json")
		_, _ = writer.Write([]byte(`{"data":[{"id":"local-one","supported_reasoning_efforts":["low"]}]}`))
	}))
	defer server.Close()
	state := t.TempDir()
	kind := models.Kind("oapi_disc2")
	endpoint := server.URL + "/v1"
	report, err := ListDiscoveredModelsBlocking(kind, state, nil, &endpoint, false)
	if err != nil || report.FromCache || len(report.Models) != 1 || report.Route != string(kind) {
		t.Fatalf("report = %+v err=%v", report, err)
	}
	if report.FetchedAt == nil || *report.FetchedAt == 0 {
		t.Fatalf("fetched_at = %v", report.FetchedAt)
	}
	if _, err := SelectDiscovered(&report, "local-one"); err != nil {
		t.Fatal(err)
	}
	if _, err := SelectDiscovered(&report, "missing"); err == nil || !strings.Contains(err.Error(), "not in the discovered list") {
		t.Fatalf("select missing = %v", err)
	}
	cached, err := ListDiscoveredModelsBlocking(kind, state, nil, &endpoint, false)
	if err != nil || !cached.FromCache || requests.Load() != 1 {
		t.Fatalf("cached = %+v err=%v requests=%d", cached, err, requests.Load())
	}
	triggered, err := ListDiscoveredModels(ctxBackground(), kind, state, nil, &endpoint, true)
	if err != nil || triggered.FromCache || requests.Load() != 2 {
		t.Fatalf("refresh = %+v err=%v requests=%d", triggered, err, requests.Load())
	}
}

func ctxBackground() context.Context { return context.Background() }

func TestDiscoveryCacheEncodingRoundTrip(t *testing.T) {
	state := t.TempDir()
	created, contextTokens, outputTokens := uint64(123), uint(200000), uint(32000)
	images, reasoningField := true, "reasoning_effort"
	efforts := []string{"low", "high"}
	list := []models.RemoteModel{{ID: "m", Created: &created, ContextTokens: &contextTokens,
		OutputTokens: &outputTokens, SupportsImages: &images, ReasoningEfforts: &efforts, ReasoningField: &reasoningField}}
	cache := DiscoveryCache{Version: DiscoveryCacheVersion, Routes: map[string]DiscoveryEntry{
		"opencode-go": {FetchedAt: 42, Models: list},
	}}
	if err := saveDiscovery(state, &cache); err != nil {
		t.Fatal(err)
	}
	loaded := LoadDiscovery(state)
	entry := loaded.Routes["opencode-go"]
	if entry.FetchedAt != 42 || !jsonEqual(mustJSON(entry.Models), mustJSON(list)) {
		t.Fatalf("loaded = %+v", loaded)
	}
	raw, err := os.ReadFile(filepath.Join(state, "model-discovery.json"))
	if err != nil {
		t.Fatal(err)
	}
	var probe map[string]any
	if json.Unmarshal(raw, &probe) != nil {
		t.Fatalf("cache is not JSON: %s", raw)
	}
}

func modelListServer(t *testing.T, status int, body func(*http.Request) string) (string, *atomic.Int32) {
	t.Helper()
	requests := &atomic.Int32{}
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		requests.Add(1)
		writer.Header().Set("Content-Type", "application/json")
		writer.WriteHeader(status)
		_, _ = writer.Write([]byte(body(request)))
	}))
	t.Cleanup(server.Close)
	return server.URL + "/v1", requests
}

func TestDiscoveredListIsDeduplicatedCachedPrivatelyAndExact(t *testing.T) {
	url, requests := modelListServer(t, 200, func(*http.Request) string {
		return `{"data":[{"id":"gpt-reviewed"},{"id":"gpt-reviewed"},{"id":"other"}]}`
	})
	state := t.TempDir()
	token := models.NewSecret("fixture-key")
	ctx := context.Background()
	report, err := ListDiscoveredModels(ctx, models.OpenAI, state, &token, &url, false)
	if err != nil || report.FromCache || report.Route != "openai-api" || len(report.Models) != 2 {
		t.Fatalf("%+v %v", report, err)
	}
	if data := readFile(t, discoveryPath(state)); strings.Contains(string(data), "fixture-key") {
		t.Fatal("the cache holds the key")
	}
	if info, err := os.Stat(discoveryPath(state)); err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatal(info, err)
	}
	second, err := ListDiscoveredModels(ctx, models.OpenAI, state, nil, &url, false)
	if err != nil || !second.FromCache || requests.Load() != 1 {
		t.Fatal(second.FromCache, requests.Load(), err)
	}
	if _, err := ListDiscoveredModels(ctx, models.OpenAI, state, &token, &url, true); err != nil || requests.Load() != 2 {
		t.Fatal("refresh did not contact the provider", err)
	}
	if id, err := SelectDiscovered(&report, "gpt-reviewed"); err != nil || id != "gpt-reviewed" {
		t.Fatal(id, err)
	}
	for _, id := range []string{"gpt-review", "GPT-REVIEWED", "bad id", ""} {
		if _, err := SelectDiscovered(&report, id); err == nil {
			t.Fatal("selected", id)
		}
	}
}

func TestDiscoveryFailsClosed(t *testing.T) {
	url, _ := modelListServer(t, 403, func(*http.Request) string { return "{}" })
	state := t.TempDir()
	token := models.NewSecret("secret-token-value")
	ctx := context.Background()
	_, err := ListDiscoveredModels(ctx, models.Anthropic, state, &token, &url, true)
	if err == nil || strings.Contains(err.Error(), "secret-token-value") {
		t.Fatal(err)
	}
	for _, kind := range []models.Kind{models.Codex, models.Claude} {
		if _, err := ListDiscoveredModels(ctx, kind, state, &token, nil, true); err == nil {
			t.Fatal("listed a subscription route", kind)
		}
	}
	if _, err := DiscoveryCredential(models.OpenAI, state, nil); err == nil || !strings.Contains(err.Error(), "not configured") {
		t.Fatal(err)
	}
}

func TestCompatibleDiscoveryIsScopedToTheSelectedCredential(t *testing.T) {
	url, requests := modelListServer(t, 200, func(request *http.Request) string {
		effort := "low"
		if strings.Contains(request.Header.Get("Authorization"), "second-key") {
			effort = "high"
		}
		return `{"data":[{"id":"same","supported_reasoning_efforts":["` + effort + `"]}]}`
	})
	state := t.TempDir()
	kind := models.Kind("oapi_scoped")
	store := CredentialStore(state)
	for index, test := range []struct {
		key    string
		effort models.ReasoningEffort
	}{{"first-key", models.EffortLow}, {"second-key", models.EffortHigh}} {
		account, err := store.AddAccount(kind.CredentialID(), models.NewAPIKey(test.key), nil)
		if err != nil {
			t.Fatal(err)
		}
		if err := store.Select(kind.CredentialID(), account.ID); err != nil {
			t.Fatal(err)
		}
		// The selected stored key wins over the environment.
		environment := "environment-key"
		token, err := DiscoveryCredential(kind, state, &environment)
		if err != nil || token.Expose() != test.key {
			t.Fatal(err)
		}
		plan := CompatibleReasoningPlan(kind, state, &url, "same")
		if plan == nil || len(plan.Supported) != 1 || plan.Supported[0] != test.effort || requests.Load() != int32(index+1) {
			t.Fatalf("%+v requests %d", plan, requests.Load())
		}
	}
}
