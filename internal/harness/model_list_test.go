package harness

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func modelListConfig(t *testing.T) Config {
	t.Helper()
	// No key from the environment configures a route or starts a discovery.
	for _, kind := range []models.Kind{models.Codex, models.Claude, models.CommandCode, models.CommandCodeSub,
		models.OpenAI, models.Anthropic, models.OpenCode, models.OpenCodeGo} {
		// Setenv restores the value after the test.
		t.Setenv(kind.APIKeyVariable(), "")
		testutil.Check(t, os.Unsetenv(kind.APIKeyVariable()))
	}
	config := DefaultConfig()
	config.Workspace, config.StateDir = t.TempDir(), filepath.Join(t.TempDir(), "state")
	return config
}

func listModelRows(t *testing.T, config Config, current string) []map[string]any {
	t.Helper()
	rows, err := ListModelRows(&config, current)
	if err != nil {
		t.Fatal(err)
	}
	return rows
}

func modelRowsFor(rows []map[string]any, provider, id string) []map[string]any {
	found := []map[string]any{}
	for _, row := range rows {
		if row["provider"] == provider && (id == "" || row["id"] == id) {
			found = append(found, row)
		}
	}
	return found
}

func TestModelListDescribesEveryCatalogRow(t *testing.T) {
	config := modelListConfig(t)
	kind := models.OpenAI
	config.Provider = &kind
	rows := listModelRows(t, config, "gpt-4.1-mini")
	if len(rows) != len(models.AllModels()) || rows[0]["id"] != "gpt-4.1-mini" || rows[0]["current"] != true {
		t.Fatal(len(rows), rows[0])
	}
	for _, row := range rows {
		for _, field := range []string{"provider", "id", "name", "context_tokens", "output_tokens", "reasoning_efforts", "label", "current"} {
			if _, ok := row[field]; !ok {
				t.Fatal("missing", field, row["id"])
			}
		}
	}
	for _, want := range []struct {
		provider, id, name string
		label              []string
	}{
		{"openai", "gpt-4.1-mini", "GPT-4.1 mini", []string{"openai · GPT-4.1 mini (gpt-4.1-mini)", "ctx 1.05M", "out 32k", "reasoning: none"}},
		{"claude", "claude-haiku-4-5", "Claude Haiku 4.5 (latest)", []string{"ctx 200k", "out 64k", "reasoning: none,minimal,low,medium,high"}},
		{"opencode-go", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash", []string{"ctx 1M", "out 384k", "reasoning: low,medium,high,max"}},
	} {
		found := modelRowsFor(rows, want.provider, want.id)
		if len(found) != 1 || found[0]["name"] != want.name {
			t.Fatal(want.id, found)
		}
		for _, part := range want.label {
			if !strings.Contains(found[0]["label"].(string), part) {
				t.Error(want.id, found[0]["label"], "lacks", part)
			}
		}
	}
}

func TestModelListKeepsConfiguredProvidersAndTheCurrentRoute(t *testing.T) {
	config := modelListConfig(t)
	oauthAccount(t, config.StateDir, "claude", "claude")
	kind := models.Codex
	config.Provider = &kind
	rows := listModelRows(t, config, "my-own-model")
	if rows[0]["id"] != "my-own-model" || len(modelRowsFor(rows, "codex", "")) != 1 ||
		len(modelRowsFor(rows, "claude", "")) == 0 || len(modelRowsFor(rows, "openai", "")) != 0 {
		t.Fatal(len(rows), rows[0])
	}
	for _, row := range rows {
		if row["configured"] != true && row["current"] != true {
			t.Fatal("unconfigured row", row["id"])
		}
	}
}

func TestModelListMergesDiscoveredGoModels(t *testing.T) {
	bundled := []string{}
	for _, entry := range models.AllModels() {
		if entry.Provider == models.OpenCodeGo {
			bundled = append(bundled, entry.ID)
		}
	}
	for _, reply := range []struct {
		status int
		body   string
		added  []string
	}{
		{200, `{"data":[{"id":"deepseek-v4.1-flash"},{"id":"kimi-k3"},{"id":"glm-99"},{"id":"deepseek-v4.1-flash"}]}`, []string{"glm-99"}},
		{403, `{}`, nil},
		{200, `{"data":[]}`, nil},
	} {
		config := modelListConfig(t)
		authorization := ""
		host := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			authorization = r.Header.Get("Authorization")
			w.WriteHeader(reply.status)
			testutil.Write(t, w, reply.body)
		}))
		endpoint := host.URL + "/v1/chat/completions"
		config.Endpoint = &endpoint
		account := oauthAccount(t, config.StateDir, "opencode-go", "go")
		rows := modelRowsFor(listModelRows(t, config, ""), "opencode-go", "")
		host.Close()
		ids := []string{}
		for _, row := range rows {
			ids = append(ids, row["id"].(string))
		}
		slices.Sort(ids)
		want := append(slices.Clone(bundled), reply.added...)
		slices.Sort(want)
		if !slices.Equal(ids, want) || authorization != "Bearer fixture-go" || account.ID == "" {
			t.Error(reply.status, reply.body, ids, authorization)
		}
		if len(reply.added) > 0 && modelRowsFor(rows, "opencode-go", "glm-99")[0]["name"] != "GLM 99" {
			t.Error("name", rows)
		}
	}
}
