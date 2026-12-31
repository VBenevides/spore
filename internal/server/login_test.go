package server

import (
	"bufio"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// call sends one request and returns its reply. Secrets never appear in frames.
func call(t *testing.T, input io.Writer, output *bufio.Reader, id string, command protocol.Command) map[string]any {
	t.Helper()
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	for {
		frame := readTestFrame(t, output)
		if encoded, _ := protocol.Encode(frame); strings.Contains(string(encoded), "sk-test") {
			t.Fatalf("secret in frame: %s", encoded)
		}
		if frame["id"] == id {
			return frame
		}
	}
}

func result(t *testing.T, frame map[string]any) map[string]any {
	t.Helper()
	value, ok := frame["result"].(map[string]any)
	if !ok {
		t.Fatalf("reply: %v", frame)
	}
	return value
}

func secret(t *testing.T, value string) protocol.SensitiveInput {
	t.Helper()
	var input protocol.SensitiveInput
	if err := input.UnmarshalJSON([]byte(`"` + value + `"`)); err != nil {
		t.Fatal(err)
	}
	return input
}

func TestServerLogin(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	state := server.app.Config().StateDir
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	if got := result(t, call(t, input, output, "1", protocol.LoginCommand{Provider: "openai"})); got["method"] != "api_key" {
		t.Fatal(got)
	}
	if got := call(t, input, output, "2", protocol.PromptCommand{Text: "hi"}); got["error"] == nil {
		t.Fatal("a turn started during login")
	}
	if got := result(t, call(t, input, output, "3", protocol.LoginCancelCommand{})); got["requested"] != true {
		t.Fatal(got)
	}
	if got := call(t, input, output, "4", protocol.LoginCompleteCommand{Input: secret(t, "sk-test-1")}); got["error"] == nil {
		t.Fatal("completed a cancelled login")
	}
	call(t, input, output, "5", protocol.LoginCommand{Provider: "openai"})
	if got := result(t, call(t, input, output, "6", protocol.LoginCompleteCommand{Input: secret(t, "sk-test-2")})); got["account"] == nil {
		t.Fatal(got)
	}
	accounts, err := harness.ListAccountSummaries(state, nil)
	if err != nil || len(accounts) != 1 {
		t.Fatal(accounts, err)
	}
}

func TestServerLoginEndpoint(t *testing.T) {
	remote := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		testutil.Write(t, w, `{"data":[{"id":"found-model"}]}`)
	}))
	t.Cleanup(remote.Close)
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(root, "..", filepath.Base(root)+"-state"), "none"
	kind, model, endpoint := models.Kind("oapi_first"), "old-model", remote.URL+"/v1/chat/completions"
	config.Provider, config.Model, config.Endpoint = &kind, &model, &endpoint
	config.Endpoints = map[string]string{"first": endpoint}
	_, input, output, _ := serveTestApplication(t, config)
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	steps := []struct{ input, method string }{
		{"second", "compatible_endpoint"}, {endpoint, "compatible_key"},
	}
	if got := result(t, call(t, input, output, "1", protocol.LoginCommand{Provider: "openai-compatible"})); got["method"] != "compatible_name" {
		t.Fatal(got)
	}
	for _, step := range steps {
		got := result(t, call(t, input, output, step.method, protocol.LoginCompleteCommand{Input: secret(t, step.input)}))
		if got["method"] != step.method {
			t.Fatal(got)
		}
	}
	if got := result(t, call(t, input, output, "2", protocol.LoginCompleteCommand{Input: secret(t, "sk-test-3")})); got["provider"] != "oapi_second" {
		t.Fatal(got)
	}
	snapshot := result(t, call(t, input, output, "3", protocol.StateCommand{}))
	if snapshot["provider"] != "oapi_second" || snapshot["model"] != "found-model" {
		t.Fatalf("%v %v", snapshot["provider"], snapshot["model"])
	}
}

func TestServerDeviceLogin(t *testing.T) {
	remote := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		replies := map[string]string{
			"/auth/device/code":  `{"device_code":"sk-test-device","user_code":"ABCD","verification_uri_complete":"/activate","expires_in":60,"interval":1}`,
			"/auth/device/token": `{"access_token":"sk-test-access","refresh_token":"sk-test-refresh","expires_in":3600}`,
			"/api/user":          `{"id":"user-1","email":"someone@example.com"}`,
			"/api/orgs":          `[{"id":"org-1","name":"Team"}]`,
		}
		testutil.Write(t, w, replies[r.URL.Path])
	}))
	t.Cleanup(remote.Close)
	server, input, output, _ := startTestServer(t, `[]`)
	// The request loop reads this only after the first request.
	server.deviceFlow = func(models.Kind) (models.DeviceFlow, error) { return models.DeviceFlowFor(remote.URL) }
	state := server.app.Config().StateDir
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	challenge := result(t, call(t, input, output, "1", protocol.LoginCommand{Provider: "opencode-go"}))
	if challenge["method"] != "device" || challenge["user_code"] != "ABCD" {
		t.Fatal(challenge)
	}
	for {
		frame := readTestFrame(t, output)
		if frame["method"] != "login" {
			continue
		}
		params := frame["params"].(map[string]any)
		if params["login_id"] != "1" || params["status"] != "success" {
			t.Fatal(params)
		}
		break
	}
	accounts, err := harness.ListAccountSummaries(state, nil)
	if err != nil || len(accounts) != 1 {
		t.Fatal(accounts, err)
	}
}
