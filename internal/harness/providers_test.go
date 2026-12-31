package harness

import (
	"context"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

type providerOutcome int

const (
	outcomeReply providerOutcome = iota
	outcomeError
	outcomeQuota
	outcomeWrappedQuota
)

type mockProvider struct {
	info     models.ModelInfo
	outcome  providerOutcome
	calls    *atomic.Int32
	images   bool
	requests *[]models.Request
	mu       *sync.Mutex
}

func (m *mockProvider) Model() models.ModelInfo           { return m.info }
func (m *mockProvider) SupportsImages() bool              { return m.images }
func (m *mockProvider) WithoutReasoning() models.Provider { return nil }
func (m *mockProvider) Stream(_ context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	m.calls.Add(1)
	if m.requests != nil {
		m.mu.Lock()
		*m.requests = append(*m.requests, request)
		m.mu.Unlock()
	}
	switch m.outcome {
	case outcomeReply:
		return models.Reply{Text: m.info.ID + " reply"}, nil
	case outcomeError:
		return models.Reply{}, models.ProviderError("provider failed")
	case outcomeQuota:
		return models.Reply{}, models.ErrQuota
	case outcomeWrappedQuota:
		return models.Reply{}, &models.Error{Kind: models.RetryExhausted, Attempts: 2, Source: models.ErrQuota}
	}
	return models.Reply{}, nil
}

func newMockProvider(id string, context, output uint, outcome providerOutcome, images bool, requests *[]models.Request, mu *sync.Mutex) (models.Provider, *atomic.Int32) {
	calls := &atomic.Int32{}
	return &mockProvider{
		info:    models.ModelInfo{ID: id, ContextTokens: context, OutputTokens: output, Tools: true},
		outcome: outcome, calls: calls, images: images, requests: requests, mu: mu,
	}, calls
}

func testProviderRequest() models.Request {
	return models.Request{System: "test", Messages: []models.Message{{Role: "user", Text: "hello"}}, MaxOutputTokens: 16}
}

func drainEvents(t *testing.T, provider models.Provider, request models.Request) (models.Reply, error) {
	t.Helper()
	events := make(chan models.Event, 16)
	done := make(chan struct{})
	go func() {
		for range events {
		}
		close(done)
	}()
	reply, err := provider.Stream(context.Background(), request, events)
	close(events)
	<-done
	return reply, err
}

func TestQuotaFallbackRoutesAndMetadata(t *testing.T) {
	var mu sync.Mutex
	primary, primaryCalls := newMockProvider("primary", 100, 10, outcomeQuota, true, nil, &mu)
	secondary, secondaryCalls := newMockProvider("secondary", 200, 20, outcomeReply, true, nil, &mu)
	var events []models.Event
	routes := []models.Provider{primary, secondary}
	chain, used := quotaFallbackChain(routes)
	chain.withProviderIDs([]models.Kind{models.OpenAI, models.Anthropic}).withRoles([]string{"primary", "secondary"})
	eventsChannel := make(chan models.Event, 16)
	reply, err := chain.Stream(context.Background(), testProviderRequest(), eventsChannel)
	close(eventsChannel)
	if err != nil || reply.Text != "secondary reply" {
		t.Fatalf("reply=%q err=%v", reply.Text, err)
	}
	for event := range eventsChannel {
		events = append(events, event)
	}
	if primaryCalls.Load() != 1 || secondaryCalls.Load() != 1 || used.Load() != 1 {
		t.Fatalf("calls %d/%d used %d", primaryCalls.Load(), secondaryCalls.Load(), used.Load())
	}
	foundRoute := false
	for _, event := range events {
		if route, ok := event.(models.RouteEvent); ok {
			if route.Model != "secondary" || route.Role == nil || *route.Role != "secondary" {
				t.Fatalf("route event %+v", route)
			}
			foundRoute = true
		}
	}
	if !foundRoute {
		t.Fatal("route switch was not announced")
	}
	if chain.Model().ID != "secondary" || chain.Model().ContextTokens != 200 {
		t.Fatalf("model metadata %+v", chain.Model())
	}
	if _, err := chain.Stream(context.Background(), testProviderRequest(), make(chan models.Event, 16)); err != nil {
		t.Fatal(err)
	}
	if primaryCalls.Load() != 1 || secondaryCalls.Load() != 2 {
		t.Fatal("later calls did not stay on secondary")
	}
}

func TestQuotaFallbackStripsImagesSkipsUnfitAndExhausts(t *testing.T) {
	var mu sync.Mutex
	image, _ := models.NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
	request := testProviderRequest()
	request.Messages = []models.Message{{Role: "user", Text: "look", Images: []models.ImagePart{image}}, {Role: "user", Text: "plain"}}
	primary, _ := newMockProvider("primary", 1000, 20, outcomeQuota, true, nil, &mu)
	var captured []models.Request
	secondary, _ := newMockProvider("secondary", 1000, 20, outcomeReply, false, &captured, &mu)
	chain, used := quotaFallbackChain([]models.Provider{primary, secondary})
	if _, err := drainEvents(t, chain, request); err != nil {
		t.Fatal(err)
	}
	if used.Load() != 1 || len(captured) != 1 || captured[0].Messages[0].Text != "look" || captured[0].HasImages() {
		t.Fatalf("captured=%+v used=%d", captured, used.Load())
	}
	if chain.SupportsImages() {
		t.Fatal("secondary route supports images")
	}
	// StripImages copies the message list; the caller keeps its images.
	if !request.HasImages() {
		t.Fatal("caller request lost images")
	}

	primary2, _ := newMockProvider("primary", 1000, 20, outcomeQuota, true, nil, &mu)
	small, smallCalls := newMockProvider("small", 5, 20, outcomeQuota, true, nil, &mu)
	large, largeCalls := newMockProvider("large", 1000, 20, outcomeReply, true, nil, &mu)
	chain2, _ := quotaFallbackChain([]models.Provider{primary2, small, large})
	reply, err := drainEvents(t, chain2, testProviderRequest())
	if err != nil || reply.Text != "large reply" || smallCalls.Load() != 0 || largeCalls.Load() != 1 {
		t.Fatalf("skip unfit failed: %q %v %d", reply.Text, err, smallCalls.Load())
	}

	all, _ := newMockProvider("only", 100, 20, outcomeWrappedQuota, true, nil, &mu)
	failing, _ := quotaFallbackChain([]models.Provider{all})
	if _, err := drainEvents(t, failing, testProviderRequest()); err == nil {
		t.Fatal("exhausted route succeeded")
	}
	nonQuota, _ := newMockProvider("error", 100, 20, outcomeError, true, nil, &mu)
	after, afterCalls := newMockProvider("after", 100, 20, outcomeReply, true, nil, &mu)
	failing2, _ := quotaFallbackChain([]models.Provider{nonQuota, after})
	if _, err := drainEvents(t, failing2, testProviderRequest()); err == nil || afterCalls.Load() != 0 {
		t.Fatal("non-quota failure fell back")
	}
}

func clearProviderEnvironment(t *testing.T, name string) {
	t.Helper()
	old, present := os.LookupEnv(name)
	if err := os.Unsetenv(name); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if present {
			testutil.Check(t, os.Setenv(name, old))
		} else {
			testutil.Check(t, os.Unsetenv(name))
		}
	})
}

// An exhausted route keeps the provider's explanation.
func TestExhaustedAccountsShowTheProviderText(t *testing.T) {
	clearProviderEnvironment(t, "COMMAND_CODE_API_KEY")
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "top up your credits", http.StatusTooManyRequests)
	}))
	defer server.Close()
	kind, model := models.CommandCode, "fixture-model"
	endpoint := server.URL + "/v1/chat/completions"
	for _, rotation := range []bool{false, true} {
		config := DefaultConfig()
		config.StateDir = t.TempDir()
		config.Provider, config.Model, config.Endpoint = &kind, &model, &endpoint
		config.ProviderRotation = rotation
		if _, err := CredentialStore(config.StateDir).AddAccount("commandcode", models.NewAPIKey("fixture-key"), nil); err != nil {
			t.Fatal(err)
		}
		provider, err := RouteProvider(&config, kind, model, &endpoint)
		if err != nil {
			t.Fatal(err)
		}
		_, err = provider.Stream(context.Background(), testProviderRequest(), make(chan models.Event, 16))
		if err == nil || !strings.Contains(err.Error(), "top up your credits") {
			t.Error(rotation, err)
		}
	}
}

func TestAPIKeyProviderRotatesAccountsAndOAuthBearer(t *testing.T) {
	clearProviderEnvironment(t, "OPENCODE_GO_API_KEY")
	root := t.TempDir()
	store := CredentialStore(root)
	for _, key := range []string{"fixture-first", "fixture-second"} {
		if _, err := store.AddAccount("opencode-go", models.NewAPIKey(key), nil); err != nil {
			t.Fatal(err)
		}
	}
	snapshot, _ := store.Snapshot()
	accounts := snapshot.Accounts("opencode-go")
	if err := store.Select("opencode-go", accounts[0].ID); err != nil {
		t.Fatal(err)
	}
	var requests atomic.Int32
	var mu sync.Mutex
	var headers []http.Header
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		headers = append(headers, r.Header.Clone())
		mu.Unlock()
		index := requests.Add(1)
		if index == 1 {
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusTooManyRequests)
			testutil.Write(t, w, `{"error":{"code":"insufficient_quota"}}`)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()
	kind := models.OpenCodeGo
	model := "fixture-model"
	endpoint := server.URL + "/v1/chat/completions"
	config := DefaultConfig()
	config.StateDir = root
	config.Provider = &kind
	config.Model = &model
	config.Endpoint = &endpoint
	config.ProviderRotation = false
	config.DefaultModels = &DefaultModels{Primary: &DefaultModel{Provider: kind, Model: model}}
	provider, err := RouteProvider(&config, kind, model, &endpoint)
	if err != nil {
		t.Fatal(err)
	}
	events := make(chan models.Event, 16)
	reply, err := provider.Stream(context.Background(), testProviderRequest(), events)
	if err != nil || reply.Text != "done" {
		t.Fatalf("reply=%q err=%v", reply.Text, err)
	}
	mu.Lock()
	if len(headers) != 2 {
		t.Fatalf("expected two account requests, got %d", len(headers))
	}
	if headers[0].Get("Authorization") != "Bearer fixture-first" || headers[1].Get("Authorization") != "Bearer fixture-second" {
		t.Fatal("account rotation did not use exact stored credentials")
	}
	mu.Unlock()

	// OpenCode Go OAuth reaches the wire as a bearer token with its org id.
	clearProviderEnvironment(t, "OPENCODE_GO_API_KEY")
	oauthRoot := t.TempDir()
	oauthStore := CredentialStore(oauthRoot)
	account, err := oauthStore.AddAccount("opencode-go", models.Credential{OAuth: &models.OAuthCredential{
		Access: models.NewSecret("oauth-access"), Refresh: models.NewSecret("oauth-refresh"),
		ExpiresAt: models.Now() + 3600, AccountID: strPtr("fixture-account"), OrgID: strPtr("fixture-org"),
	}}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := oauthStore.Select("opencode-go", account.ID); err != nil {
		t.Fatal(err)
	}
	var oauthHeader http.Header
	oauthServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		oauthHeader = r.Header.Clone()
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer oauthServer.Close()
	modelName := "fixture-model"
	oauthEndpoint := oauthServer.URL + "/v1/chat/completions"
	config = DefaultConfig()
	config.StateDir = oauthRoot
	config.Provider = &kind
	config.Model = &modelName
	config.Endpoint = &oauthEndpoint
	config.ProviderRotation = false
	oauthProvider, err := NewAPIKeyProvider(config)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := drainEvents(t, oauthProvider, testProviderRequest()); err != nil {
		t.Fatal(err)
	}
	if oauthHeader.Get("Authorization") != "Bearer oauth-access" || oauthHeader.Get("x-org-id") != "fixture-org" || strings.Contains(oauthHeader.Get("Authorization"), "oauth-refresh") {
		t.Fatal("OAuth bearer or org header mismatch")
	}

}

func TestAPIKeyProviderCompatibleImageDiscoveryAndCache(t *testing.T) {
	root := t.TempDir()
	store := CredentialStore(root)
	account, err := store.AddAccount("openai-compatible", models.NewAPIKey("fixture"), nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := store.Select("openai-compatible", account.ID); err != nil {
		t.Fatal(err)
	}
	var discoveryCalls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/v1/models") {
			discoveryCalls.Add(1)
			w.Header().Set("Content-Type", "application/json")
			testutil.Write(t, w, `{"data":[{"id":"local-model","architecture":{"input_modalities":["text"]}}]}`)
			return
		}
		var payload map[string]any
		_ = json.Unmarshal([]byte(`{}`), &payload)
		body := make([]byte, r.ContentLength)
		_, _ = r.Body.Read(body)
		if !strings.Contains(string(body), "Image omitted") || strings.Contains(string(body), "image_url") || !strings.Contains(string(body), "attached") {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()
	kind := models.Compatible
	model := "local-model"
	endpoint := server.URL + "/v1/chat/completions"
	config := DefaultConfig()
	config.StateDir = root
	config.Provider = &kind
	config.Model = &model
	config.Endpoint = &endpoint
	provider, err := NewAPIKeyProvider(config)
	if err != nil {
		t.Fatal(err)
	}
	image, _ := models.NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
	request := testProviderRequest()
	request.Messages = append(request.Messages, models.Message{Role: "user", Text: "attached", Images: []models.ImagePart{image}}, models.Message{Role: "user", Images: []models.ImagePart{image}})
	reply, err := drainEvents(t, provider, request)
	if err != nil || reply.Text != "ok" {
		t.Fatalf("reply=%q err=%v", reply.Text, err)
	}
	if discoveryCalls.Load() != 1 {
		t.Fatalf("discovery calls = %d", discoveryCalls.Load())
	}
	if !request.HasImages() || request.Messages[len(request.Messages)-1].Text != "" {
		t.Fatal("session history images must remain untouched")
	}
	// Cache is keyed by endpoint and credential; a changed key discovers again.
	identity := capabilityKey(endpoint, models.NewSecret("fixture"))
	capabilityCache.mu.Lock()
	if _, ok := capabilityCache.entries[identity]; !ok {
		t.Fatal("capability result was not cached")
	}
	capabilityCache.mu.Unlock()
}
