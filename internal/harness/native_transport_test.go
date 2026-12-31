package harness

import (
	"context"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestNativeTransportKeepsHostSelectedRouteAndToken(t *testing.T) {
	for _, disable := range []bool{false, true} {
		t.Run(map[bool]string{false: "reasoning default", true: "reasoning disabled"}[disable], func(t *testing.T) {
			config := promptFixture(t)
			received := make(chan map[string]any, 1)
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path != "/v1/chat/completions" {
					t.Error("host endpoint changed")
				}
				if r.Header.Get("Authorization") != "Bearer selected-test-token" {
					t.Error("host credential changed")
				}
				var body map[string]any
				if err := json.UnmarshalRead(r.Body, &body); err != nil {
					t.Error(err)
				}
				received <- body
				w.Header().Set("Content-Type", "text/event-stream")
				testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
			}))
			defer server.Close()
			kind := models.OpenAI
			model := "gpt-4.1"
			endpoint := server.URL + "/v1/chat/completions"
			config.Provider = &kind
			config.Model = &model
			config.Endpoint = &endpoint
			// Native transport must work without a stored account or auth directory.
			config.StateDir = t.TempDir() + "/unused-state"
			reply, err := NativeStream(context.Background(), &config, models.NewSecret("selected-test-token"), models.Request{System: "host", Messages: []models.Message{models.UserMessage("hello")}, MaxOutputTokens: 512}, 10000, make(chan models.Event, 128), disable)
			if err != nil || reply.Text != "ok" {
				t.Fatal(err)
			}
			body := <-received
			if body["model"] != model {
				t.Fatal("host model changed")
			}
			if _, err := os.Lstat(config.StateDir); !os.IsNotExist(err) {
				t.Fatal("transport touched host state")
			}
		})
	}
}

func TestNativeTransportRejectsInvalidLimitsBeforeNetwork(t *testing.T) {
	config := promptFixture(t)
	kind := models.OpenAI
	model := "gpt-4.1"
	endpoint := "http://127.0.0.1:1/v1/chat/completions"
	config.Provider = &kind
	config.Model = &model
	config.Endpoint = &endpoint
	_, err := NativeStream(context.Background(), &config, models.NewSecret("test"), models.Request{MaxOutputTokens: 1000}, 100, nil, false)
	if err == nil {
		t.Fatal("invalid limits accepted")
	}
}
