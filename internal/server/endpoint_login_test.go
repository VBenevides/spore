package server

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// modelHost lists one model and records the authorization header.
func modelHost(t *testing.T, model string) (string, func() []string) {
	t.Helper()
	var mu sync.Mutex
	headers := []string{}
	host := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		headers = append(headers, r.Header.Get("Authorization"))
		mu.Unlock()
		testutil.Write(t, w, `{"data":[{"id":"`+model+`"}]}`)
	}))
	t.Cleanup(host.Close)
	return host.URL + "/v1", func() []string {
		mu.Lock()
		defer mu.Unlock()
		return append([]string{}, headers...)
	}
}

func TestNamedEndpointsKeepTheirOwnURLAndKey(t *testing.T) {
	// A key in the environment must not reach an endpoint that has none.
	t.Setenv(models.Compatible.APIKeyVariable(), "other-env-key")
	config := harness.DefaultConfig()
	root := t.TempDir()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	_, input, output, _ := serveTestApplication(t, config)
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	state := config.StateDir
	next := 0
	step := func(command protocol.Command) map[string]any {
		next++
		return call(t, input, output, strconv.Itoa(next), command)
	}
	enter := func(value string) map[string]any {
		return step(protocol.LoginCompleteCommand{Input: secret(t, value)})
	}

	urls := map[string]string{}
	seen := map[string]func() []string{}
	for _, endpoint := range [][3]string{{"open", "", "model-open"}, {"local", "key-one", "model-one"}, {"lab", "key-two", "model-two"}} {
		name, key := endpoint[0], endpoint[1]
		urls[name], seen[name] = modelHost(t, endpoint[2])
		step(protocol.LoginCommand{Provider: "openai-compatible"})
		if enter("Not A Name")["error"] == nil {
			t.Fatal("accepted a bad name")
		}
		step(protocol.LoginCommand{Provider: "openai-compatible"})
		result(t, enter(name))
		if enter("http://example.com/v1")["error"] == nil {
			t.Fatal("accepted remote plain HTTP")
		}
		step(protocol.LoginCommand{Provider: "openai-compatible"})
		result(t, enter(name))
		result(t, enter(urls[name]))
		if got := result(t, enter(key)); got["provider"] != "oapi_"+name {
			t.Fatal(got)
		}
		want := ""
		if key != "" {
			want = "Bearer " + key
		}
		headers := seen[name]()
		if len(headers) == 0 || headers[0] != want {
			t.Fatal(name, headers)
		}
	}
	saved, err := os.ReadFile(filepath.Join(state, "config.yml"))
	if err != nil || strings.Contains(string(saved), "key-one") || strings.Contains(string(saved), "key-two") ||
		!strings.Contains(string(saved), "model-two") {
		t.Fatal("saved configuration", err, string(saved))
	}
	for name, url := range urls {
		got := result(t, step(protocol.LoginCommand{Provider: "oapi_" + name}))
		if got["method"] != "compatible_endpoint" || !strings.HasPrefix(got["endpoint"].(string), url) {
			t.Fatal(name, got)
		}
		route := "oapi_" + name
		accounts, err := harness.ListAccountSummaries(state, &route)
		// An empty key is an account too, so no environment key replaces it.
		if err != nil || len(accounts) != 1 {
			t.Fatal(name, accounts, err)
		}
	}
}
