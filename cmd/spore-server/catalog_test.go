package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

// catalogServer serves one added model and records each request.
func catalogServer(t *testing.T, id string) (url string, requests func() []string) {
	t.Helper()
	var mu sync.Mutex
	var seen []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		seen = append(seen, r.Method+" "+r.URL.Path+" "+fmt.Sprint(r.Header))
		mu.Unlock()
		testutil.Write(t, w, `[{"id":"`+id+`","name":"Startup Added","type":"chat","provider":"opencode-go",`+
			`"api":"openai-completions","reasoning":true,"contextWindow":333000,"maxTokens":33000,"thinkingLevelMap":{"off":null}}]`)
	}))
	t.Cleanup(server.Close)
	return server.URL + "/api/models/providers", func() []string {
		mu.Lock()
		defer mu.Unlock()
		return slices.Clone(seen)
	}
}

func (c *cli) live(env []string, args ...string) *served {
	c.t.Helper()
	c.env = env
	return c.start(append([]string{"--backend", "none", "--no-delegate", "--workspace", c.workspace, "--state-dir", c.state}, args...)...)
}

func (s *served) initialState() map[string]any {
	s.t.Helper()
	s.send("again", "initialize", `{"version":1}`)
	s.response("again")
	s.send("state", "state", "")
	state, _ := s.response("state")["result"].(map[string]any)
	return state
}

func TestStartupRefreshListsTheModelOfflineLater(t *testing.T) {
	c := newCLI(t)
	base, requests := catalogServer(t, "startup-added-go")
	first := c.live([]string{"OPENCODE_GO_API_KEY=startup-fixture-key", "SPORE_MODEL_CATALOG_URL=" + base})
	stored := filepath.Join(c.state, "model-catalog.json")
	for deadline := time.Now().Add(10 * time.Second); !strings.Contains(read(stored), "startup-added-go"); {
		if time.Now().After(deadline) {
			t.Fatal("the catalog was not stored")
		}
		time.Sleep(20 * time.Millisecond)
	}
	time.Sleep(300 * time.Millisecond)
	// Only the configured route is asked, without the key.
	got := requests()
	if len(got) != 1 || !strings.HasPrefix(got[0], "GET /api/models/providers/opencode-go ") ||
		strings.Contains(strings.ToLower(got[0]), "authorization") || strings.Contains(got[0], "startup-fixture-key") {
		t.Fatal(got)
	}
	first.stop()

	write(t, filepath.Join(c.state, "model-discovery.json"), fmt.Sprintf(
		`{"version":2,"routes":{"opencode-go":{"fetched_at":%d,"models":[{"id":"startup-discovered-go","created":null}]}}}`, time.Now().Unix()))
	second := c.live([]string{"OPENCODE_GO_API_KEY=startup-fixture-key",
		"SPORE_MODEL_CATALOG_URL=http://127.0.0.1:9/never", "SPORE_MODEL_CATALOG_REFRESH=off"})
	second.send("models", "list_models", "")
	listed := map[string]map[string]any{}
	result, _ := second.response("models")["result"].(map[string]any)
	rows, _ := result["models"].([]any)
	for _, value := range rows {
		row := value.(map[string]any)
		listed[row["id"].(string)] = row
	}
	added, discovered := listed["startup-added-go"], listed["startup-discovered-go"]
	if added == nil || discovered == nil {
		t.Fatal(result)
	}
	label, unknown := added["label"].(string), discovered["label"].(string)
	if added["provider"] != "opencode-go" || added["context_tokens"] != float64(333000) || added["output_tokens"] != float64(33000) ||
		fmt.Sprint(added["reasoning_efforts"]) != "[minimal low medium high]" ||
		!strings.Contains(label, "Startup Added") || !strings.Contains(label, "ctx 333k / out 33k") ||
		!strings.Contains(unknown, "reasoning: unknown") || !strings.Contains(unknown, "ctx ? / out ?") {
		t.Fatal(added, discovered)
	}
	second.stop()
}

func TestCatalogOptOutAndScriptsSendNoRequest(t *testing.T) {
	base, requests := catalogServer(t, "never-fetched-go")
	c := newCLI(t)
	c.live([]string{"OPENCODE_GO_API_KEY=optout-fixture-key", "SPORE_MODEL_CATALOG_URL=" + base,
		"SPORE_MODEL_CATALOG_REFRESH=off"}).stop()
	scripted := newCLI(t)
	script := write(t, filepath.Join(scripted.root, "script.json"), "[]")
	scripted.live([]string{"OPENCODE_GO_API_KEY=script-fixture-key", "SPORE_MODEL_CATALOG_URL=" + base}, "--script", script).stop()
	time.Sleep(300 * time.Millisecond)
	if len(requests()) != 0 || exists(filepath.Join(c.state, "model-catalog.json")) || exists(filepath.Join(scripted.state, "model-catalog.json")) {
		t.Fatal(requests())
	}
}

func TestSavedThinkingLevelSurvivesForAStoredModel(t *testing.T) {
	c := newCLI(t)
	write(t, filepath.Join(c.state, "model-catalog.json"), `{"version":1,"sources":{"opencode-go":{"checked_at":1,"models":[`+
		`{"provider":"opencode-go","id":"stored-level-go","name":"Stored Level","api":"openai-chat","context_tokens":300000,`+
		`"output_tokens":30000,"reasoning":true,"thinking_level_map":{"low":"low","high":"high"}}]}}}`)
	config := write(t, filepath.Join(c.state, "config.yml"),
		"default_models:\n  primary:\n    provider: opencode-go\n    model: stored-level-go\n    thinking: high\n")
	if err := os.Chmod(config, 0o600); err != nil {
		t.Fatal(err)
	}
	s := c.live([]string{"OPENCODE_GO_API_KEY=level-fixture-key", "SPORE_MODEL_CATALOG_REFRESH=off"})
	state := s.initialState()
	primary, _ := state["default_models"].(map[string]any)["primary"].(map[string]any)
	if state["model"] != "stored-level-go" || state["reasoning_effort"] != "high" || primary["thinking"] != "high" {
		t.Fatal(state["model"], state["reasoning_effort"], primary)
	}
	s.stop()
}
