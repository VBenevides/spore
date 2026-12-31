package server

import (
	"context"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func proxyStatus(t *testing.T, controller *ProxyController, action string) map[string]any {
	t.Helper()
	got, err := controller.Execute(protocol.ProxyAction{Action: action})
	if err != nil {
		t.Fatal(action, err)
	}
	return got.(map[string]any)
}

func logRows(t *testing.T, status map[string]any) []any {
	t.Helper()
	rows, ok := status["logs"].([]any)
	if !ok {
		t.Fatal(status)
	}
	return rows
}

// Two controllers on one state directory act as two processes: the owner lock
// belongs to one open file.
func TestOneProxyOwnerWithAPinnedRouteAndPrivateLogs(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "sk-test-proxy")
	t.Setenv("TMPDIR", "/tmp")
	free, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := free.Addr().(*net.TCPAddr).Port
	testutil.Close(t, free)
	config := liveRouteConfig(t)
	state := privateRoot(t)
	kind, model := models.OpenAI, "gpt-4.1"
	config.StateDir, config.Provider, config.Model = state, &kind, &model
	config.APIProxy.Port = uint16(port)
	app := openCompatible(t, config)
	owner := NewProxyController(app, state)
	defer owner.Stop()
	proxyStatus(t, owner, "enable")
	// A later model selection does not move the running listener.
	other := config
	otherKind, otherModel := models.Anthropic, "other-model"
	other.Provider, other.Model, other.APIProxy.Port = &otherKind, &otherModel, uint16(port)+1
	key, err := os.ReadFile(ProxyKeyPath(state))
	if err != nil {
		t.Fatal(err)
	}
	token := strings.TrimSpace(string(key))
	send := func(path string, header http.Header) (int, string) {
		t.Helper()
		request, err := http.NewRequestWithContext(context.Background(), "GET", "http://127.0.0.1:"+strconv.Itoa(port)+path, nil)
		if err != nil {
			t.Fatal(err)
		}
		request.Header = header
		response, err := http.DefaultClient.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, response.Body)
		body, _ := io.ReadAll(response.Body)
		return response.StatusCode, string(body)
	}
	bearer := "Bearer " + token
	for range 31 {
		if status, body := send("/v1/models", http.Header{"Authorization": {bearer}}); status != 200 || !strings.Contains(body, `"gpt-4.1"`) {
			t.Fatal(status, body)
		}
	}
	for _, c := range []struct {
		header http.Header
		want   int
	}{
		{http.Header{"X-Api-Key": {token}}, 200},
		{http.Header{"Authorization": {bearer}, "X-Api-Key": {token}}, 200},
		{http.Header{"Authorization": {bearer}, "X-Api-Key": {"0000"}}, 401},
		{http.Header{"X-Api-Key": {token, token}}, 401},
		{http.Header{}, 401},
	} {
		status, body := send("/v1/models", c.header)
		if status != c.want || strings.Contains(body, token) {
			t.Error(c.header, status, body)
		}
	}
	if status, _ := send("/secret-path?secret-token=yes", http.Header{"Authorization": {"Bearer secret-credential"}}); status != 401 {
		t.Fatal(status)
	}
	report := proxyStatus(t, owner, "status")
	rows := logRows(t, report)
	last := rows[len(rows)-1].(map[string]any)
	encoded, err := protocol.Encode(report)
	if err != nil || len(rows) != 30 || last["status"] != float64(401) || last["error"] != "A proxy API key is required" ||
		strings.Contains(string(encoded), "secret-") || strings.Contains(string(encoded), token) {
		t.Fatal(len(rows), last, err)
	}
	second := NewProxyController(openCompatible(t, other), state)
	defer second.Stop()
	seen := proxyStatus(t, second, "enable")
	active := seen["active_configuration"].(map[string]any)
	if seen["enabled"] != true || seen["port"] != float64(port) || active["provider_model"] != "openai/gpt-4.1" || len(logRows(t, seen)) != 30 {
		t.Fatal(seen)
	}
	if view := proxyStatus(t, second, "log"); view["view"] != "logs" || len(logRows(t, view)) != 30 {
		t.Fatal(view)
	}
	proxyStatus(t, second, "disable")
	if second.Enabled() || owner.Enabled() {
		t.Fatal("the owner did not stop")
	}
	owner.Stop()
	// The old report is not a live listener.
	if got := proxyStatus(t, owner, "status"); got["enabled"] != false {
		t.Fatal(got)
	}
	next := NewProxyController(app, state)
	defer next.Stop()
	proxyStatus(t, next, "enable")
	if !next.Enabled() {
		t.Fatal("no new owner")
	}
}
