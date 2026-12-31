package harness

import (
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

const chatReply = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"

// fakeChatServer serves a model list and a chat reply. It records chat bodies.
func fakeChatServer(t *testing.T, list func() (int, string)) (string, func() []string) {
	var mu sync.Mutex
	var bodies []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/v1/models") {
			status, body := list()
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(status)
			testutil.Write(t, w, body)
			return
		}
		data, _ := io.ReadAll(r.Body)
		mu.Lock()
		bodies = append(bodies, string(data))
		mu.Unlock()
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, chatReply)
	}))
	t.Cleanup(server.Close)
	return server.URL + "/v1", func() []string {
		mu.Lock()
		defer mu.Unlock()
		return bodies
	}
}

func compatibleProvider(t *testing.T, endpoint, model string, effort *models.ReasoningEffort, state string) *APIKeyProvider {
	t.Helper()
	kind := models.Compatible
	config := DefaultConfig()
	config.StateDir = state
	config.Provider = &kind
	config.Model = &model
	config.Endpoint = &endpoint
	config.ReasoningEffort = effort
	provider, err := NewAPIKeyProvider(config)
	must(t, err)
	return provider
}

func TestProviderDiscoveredEffortReachesTheRequest(t *testing.T) {
	endpoint, bodies := fakeChatServer(t, func() (int, string) {
		return 200, `{"data":[{"id":"local","supported_reasoning_efforts":["low","high"]}]}`
	})
	state := t.TempDir()
	key := models.NewSecret("fixture")
	_, err := ListDiscoveredModels(context.Background(), models.Compatible, state, &key, &endpoint, false)
	must(t, err)
	high := models.EffortHigh
	provider := compatibleProvider(t, endpoint, "local", &high, state)
	events := make(chan models.Event, 16)
	_, err = provider.attempt(context.Background(), key, nil, nil, testProviderRequest(), events)
	must(t, err)
	var body struct {
		Effort string `json:"reasoning_effort"`
	}
	if sent := bodies(); len(sent) != 1 || json.Unmarshal([]byte(sent[0]), &body) != nil || body.Effort != "high" {
		t.Fatal(sent)
	}
}

func TestProviderImageSupportCache(t *testing.T) {
	var calls atomic.Int32
	var failing atomic.Bool
	failing.Store(true)
	endpoint, _ := fakeChatServer(t, func() (int, string) {
		calls.Add(1)
		status := 200
		if failing.Load() {
			status = 500
		}
		return status, `{"data":[{"id":"text","architecture":{"input_modalities":["text"]}},{"id":"vision","architecture":{"input_modalities":["text","image"]}}]}`
	})
	state := t.TempDir()
	text := compatibleProvider(t, endpoint, "text", nil, state)
	vision := compatibleProvider(t, endpoint, "vision", nil, state)
	first, second := models.NewSecret("first"), models.NewSecret("second")
	check := func(provider *APIKeyProvider, key models.Secret, support, known bool, total int32) {
		t.Helper()
		gotSupport, gotKnown, err := provider.imageSupport(context.Background(), key, false)
		if err != nil || gotSupport != support || gotKnown != known || calls.Load() != total {
			t.Fatal(gotSupport, gotKnown, err, calls.Load())
		}
	}
	// A failure is not cached.
	check(text, first, false, false, 1)
	failing.Store(false)
	check(text, first, false, true, 2)
	check(text, first, false, true, 2)
	check(vision, first, true, true, 2)
	check(text, second, false, true, 3)
	identity := capabilityKey(endpoint, first)
	if identity == capabilityKey("http://127.0.0.1:1/v1", first) {
		t.Fatal("endpoint is not part of the identity")
	}
	capabilityCache.mu.Lock()
	entry := capabilityCache.entries[identity]
	entry.fetchedAt = time.Now().Add(-time.Duration(CompatibleDiscoveryCacheTTL) * time.Second)
	capabilityCache.entries[identity] = entry
	capabilityCache.mu.Unlock()
	check(text, first, false, true, 4)
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, _, err := text.imageSupport(cancelled, models.NewSecret("third"), false); !errors.Is(err, models.ErrCancelled) {
		t.Fatal(err)
	}
}

func TestProviderModalitiesControlImages(t *testing.T) {
	for modalities, omitted := range map[string]bool{
		`,"architecture":{"input_modalities":["text"]}`:         true,
		`,"architecture":{"input_modalities":["text","image"]}`: false,
		`,"architecture":{"input_modalities":[]}`:               false,
		``: false,
	} {
		endpoint, bodies := fakeChatServer(t, func() (int, string) {
			return 200, `{"data":[{"id":"local-model"` + modalities + `}]}`
		})
		provider := compatibleProvider(t, endpoint, "local-model", nil, t.TempDir())
		image, err := models.NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
		must(t, err)
		request := testProviderRequest()
		request.Messages = append(request.Messages,
			models.Message{Role: "user", Text: "attached", Images: []models.ImagePart{image}},
			models.Message{Role: "user", Images: []models.ImagePart{image}})
		events := make(chan models.Event, 16)
		reply, err := provider.attempt(context.Background(), models.NewSecret(""), nil, nil, request, events)
		if err != nil || reply.Text != "ok" {
			t.Fatal(modalities, reply.Text, err)
		}
		sent := strings.Join(bodies(), "")
		if strings.Contains(sent, "image_url") == omitted || !strings.Contains(sent, "attached") ||
			strings.Contains(sent, "Image omitted") != omitted {
			t.Fatal(modalities, sent)
		}
		if !request.HasImages() || request.Messages[len(request.Messages)-1].Text != "" {
			t.Fatal("history changed")
		}
	}
}

func TestProviderGoOAuthBearerWithEachTransport(t *testing.T) {
	clearProviderEnvironment(t, "OPENCODE_GO_API_KEY")
	var header http.Header
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		header = r.Header.Clone()
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, chatReply)
	}))
	defer server.Close()
	state := t.TempDir()
	store := CredentialStore(state)
	account, err := store.AddAccount("opencode-go", models.Credential{OAuth: &models.OAuthCredential{
		Access: models.NewSecret("oauth-access"), Refresh: models.NewSecret("oauth-refresh"),
		ExpiresAt: models.Now() + 3600, AccountID: strPtr("fixture-account"), OrgID: strPtr("fixture-org"),
	}}, nil)
	must(t, err)
	must(t, store.Select("opencode-go", account.ID))
	kind := models.OpenCodeGo
	endpoint := server.URL + "/v1/chat/completions"
	config := DefaultConfig()
	config.StateDir = state
	config.Provider = &kind
	config.Endpoint = &endpoint
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		config.AgentBackend = agent.Composition{Preset: source}
		provider, err := NewAPIKeyProvider(config)
		must(t, err)
		header = nil
		_, err = drainEvents(t, provider, testProviderRequest())
		must(t, err)
		if header.Get("Authorization") != "Bearer oauth-access" || header.Get("X-Org-Id") != "fixture-org" {
			t.Fatal(source, "wrong OAuth headers")
		}
	}
}

func TestProviderKeepsLimitsAndPlanAfterInvalidation(t *testing.T) {
	clearProviderEnvironment(t, "OPENCODE_GO_API_KEY")
	state := t.TempDir()
	kind, model, high := models.OpenCodeGo, "hy4-flash", models.EffortHigh
	config := DefaultConfig()
	config.StateDir = state
	config.Provider = &kind
	config.Model = &model
	config.ReasoningEffort = &high
	limits := func(context, output uint) {
		t.Helper()
		provider, err := NewAPIKeyProvider(config)
		must(t, err)
		if info := provider.Model(); info.ID != model || info.ContextTokens != context || info.OutputTokens != output {
			t.Fatal(info)
		}
	}
	// The bundled catalog applies without a discovery cache.
	limits(1_048_576, 65_536)
	if _, _, ok := DiscoveryLimits(kind, state, model); ok {
		t.Fatal("limits without a cache")
	}
	writeDiscoveryCache(t, state, `{"version":2,"routes":{"opencode-go":{"fetched_at":100,"models":[`+
		`{"id":"hy4-flash","created":null,"context_tokens":1000000,"output_tokens":65536,"reasoning_efforts":["none","high"],"reasoning_field":"reasoning_content"}]}}}`)
	must(t, InvalidateDiscovery(state, kind))
	if entry := LoadDiscovery(state).Routes["opencode-go"]; entry.FetchedAt != 0 {
		t.Fatal(entry.FetchedAt)
	}
	if ReasoningPlanFromCache(kind, state, model) == nil {
		t.Fatal("plan was lost")
	}
	limits(1_000_000, 65_536)
	must(t, os.Remove(discoveryPath(state)))
	limits(1_048_576, 65_536)
}

func TestProviderTriesEveryAccountBeforeQuota(t *testing.T) {
	clearProviderEnvironment(t, "OPENCODE_GO_API_KEY")
	var mu sync.Mutex
	var seen []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		seen = append(seen, r.Header.Get("Authorization"))
		mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusTooManyRequests)
		testutil.Write(t, w, `{"error":{"code":"insufficient_quota"}}`)
	}))
	defer server.Close()
	state := t.TempDir()
	store := CredentialStore(state)
	for _, key := range []string{"fixture-first", "fixture-second"} {
		_, err := store.AddAccount("opencode-go", models.NewAPIKey(key), nil)
		must(t, err)
	}
	snapshot, err := store.Snapshot()
	must(t, err)
	must(t, store.Select("opencode-go", snapshot.Accounts("opencode-go")[0].ID))
	kind, model := models.OpenCodeGo, "fixture-model"
	endpoint := server.URL + "/v1/chat/completions"
	config := DefaultConfig()
	config.StateDir = state
	config.Provider = &kind
	config.Model = &model
	config.ProviderRotation = false
	config.DefaultModels = &DefaultModels{}
	provider, err := RouteProvider(&config, kind, model, &endpoint)
	must(t, err)
	_, err = drainEvents(t, provider, testProviderRequest())
	if !errors.Is(err, models.ErrQuota) {
		t.Fatal(err)
	}
	mu.Lock()
	defer mu.Unlock()
	if len(seen) != 2 || seen[0] != "Bearer fixture-first" || seen[1] != "Bearer fixture-second" {
		t.Fatal("not every account was tried", len(seen))
	}
	snapshot, err = store.Snapshot()
	must(t, err)
	if active, ok := snapshot.Active("opencode-go", models.Now()); ok {
		t.Fatal("an exhausted account is active", active.ID)
	}
}
