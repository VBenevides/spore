package server

import (
	"net/http"
	"net/http/httptest"
	"slices"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// compatibleConfig selects a compatible endpoint whose model list answer serves.
func compatibleConfig(t *testing.T, answer http.HandlerFunc) harness.Config {
	t.Helper()
	endpoint := httptest.NewServer(answer)
	t.Cleanup(endpoint.Close)
	config := liveRouteConfig(t)
	kind, model, url := models.Compatible, "m", endpoint.URL+"/v1/chat/completions"
	config.Provider, config.Model, config.Endpoint = &kind, &model, &url
	return config
}

func levelList(level string) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"id":"m","supported_reasoning_efforts":["` + level + `"]}]}`))
	}
}

func silentList(w http.ResponseWriter, r *http.Request) {
	select {
	case <-r.Context().Done():
	case <-time.After(20 * time.Second):
	}
}

func initialLevels(t *testing.T, app Application) []string {
	t.Helper()
	levels, ok := app.Snapshot()["reasoning_efforts"].([]string)
	if !ok {
		t.Fatalf("levels: %#v", app.Snapshot()["reasoning_efforts"])
	}
	return levels
}

func waitLevels(t *testing.T, app Application, level string) {
	t.Helper()
	for deadline := time.Now().Add(10 * time.Second); !slices.Equal(app.ReasoningLevels(), []string{level}); {
		if time.Now().After(deadline) {
			t.Fatal("no levels:", app.ReasoningLevels())
		}
		time.Sleep(20 * time.Millisecond)
	}
}

func openCompatible(t *testing.T, config harness.Config) Application {
	t.Helper()
	app, err := openTestApplication(config, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = app.Close() })
	return app
}

func TestSilentModelListDoesNotDelayTheFirstSnapshot(t *testing.T) {
	config := compatibleConfig(t, silentList)
	started := time.Now()
	app := openCompatible(t, config)
	if levels := initialLevels(t, app); len(levels) != 0 || time.Since(started) > 10*time.Second {
		t.Fatal(levels, time.Since(started))
	}
}

func TestFailedModelListIsNotRepeatedBySnapshots(t *testing.T) {
	var requests atomic.Int64
	config := compatibleConfig(t, func(w http.ResponseWriter, _ *http.Request) {
		requests.Add(1)
		w.WriteHeader(500)
	})
	app := openCompatible(t, config)
	app.Snapshot()
	time.Sleep(500 * time.Millisecond)
	for range 10 {
		if levels := initialLevels(t, app); len(levels) != 0 {
			t.Fatal(levels)
		}
	}
	time.Sleep(200 * time.Millisecond)
	if got := requests.Load(); got != 1 {
		t.Fatal("requests:", got)
	}
}

func TestLaterStateEventCarriesTheLevels(t *testing.T) {
	list := levelList("low")
	config := compatibleConfig(t, func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(500 * time.Millisecond)
		list(w, r)
	})
	_, input, output, _ := serveTestApplication(t, config)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	for {
		snapshot, _ := nextEvent(t, output, "state")["snapshot"].(map[string]any)
		if levels, _ := snapshot["reasoning_efforts"].([]any); slices.Equal(levels, []any{"low"}) {
			break
		}
	}
	// Another endpoint never answers, so the old levels must not appear.
	silent := compatibleConfig(t, silentList)
	silent.StateDir, silent.Workspace = config.StateDir, config.Workspace
	if levels := initialLevels(t, openCompatible(t, silent)); len(levels) != 0 {
		t.Fatal(levels)
	}
}

func TestNewKeyDoesNotShowTheOldLevels(t *testing.T) {
	var requests atomic.Int64
	list := levelList("high")
	config := compatibleConfig(t, func(w http.ResponseWriter, r *http.Request) {
		requests.Add(1)
		list(w, r)
	})
	app := openCompatible(t, config)
	app.Snapshot()
	waitLevels(t, app, "high")
	seen := requests.Load()
	if _, err := harness.CredentialStore(config.StateDir).AddAccount(models.Compatible.CredentialID(), models.NewAPIKey("new-key"), nil); err != nil {
		t.Fatal(err)
	}
	if levels := initialLevels(t, app); len(levels) != 0 {
		t.Fatal("old levels", levels)
	}
	waitLevels(t, app, "high")
	if requests.Load() <= seen {
		t.Fatal("the new key sent no request")
	}
}
