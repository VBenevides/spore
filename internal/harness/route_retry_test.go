package harness

import (
	"context"
	"encoding/json/v2"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestAdmissionRejectionReplaysOnTheNextRoute(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		var request struct {
			Model string `json:"model"`
		}
		_ = json.Unmarshal(data, &request)
		if request.Model != "second-model" {
			http.Error(w, "no such model", http.StatusNotFound)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()

	for _, retry := range []bool{true, false} {
		config := routesConfig(t)
		config.ProviderRetries, config.AutoContinueOnQuota = 0, retry
		config.Endpoints = map[string]string{}
		first, second := models.Kind(protocol.EndpointPrefix+"first"), models.Kind(protocol.EndpointPrefix+"second")
		for _, kind := range []models.Kind{first, second} {
			name, _ := kind.Endpoint()
			config.Endpoints[name] = server.URL + "/v1/chat/completions"
			_, err := CredentialStore(config.StateDir).AddAccount(kind.CredentialID(), models.NewAPIKey("fixture"), nil)
			must(t, err)
		}
		config.DefaultModels = &DefaultModels{
			Primary:   &DefaultModel{Provider: first, Model: "first-model"},
			Secondary: &DefaultModel{Provider: second, Model: "second-model"},
		}
		app := openRoute(t, config, first, "first-model", "primary")
		events := make(chan agent.Event, 256)
		reply, err := app.RunPrompt(context.Background(), "hello", events)
		close(events)
		var finished []string
		notices := ""
		for event := range events {
			switch event := event.(type) {
			case protocol.TurnFinishedEvent:
				finished = append(finished, event.Status)
			case protocol.NoticeEvent:
				notices += event.Message
			}
		}
		if retry {
			if err != nil || reply != "done" || len(finished) != 1 || finished[0] != "completed" ||
				!strings.Contains(notices, "cannot serve this request") || app.config.ModelID() != "second-model" {
				t.Fatal(reply, err, finished, notices)
			}
		} else if err == nil || len(finished) != 1 || finished[0] != "failed" || app.config.ModelID() != "first-model" {
			t.Fatal(reply, err, finished, notices)
		}
		testutil.Close(t, app)
	}
}

func TestSkillMetadataTextDropsControlCharacters(t *testing.T) {
	if got := metadataText("Zeta\x1b[2J\tbody "+strings.Repeat("x", 300), 256); len(got) != 256 || !strings.HasPrefix(got, "Zeta[2Jbody xx") {
		t.Fatal(len(got), got)
	}
}
