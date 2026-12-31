package server

import (
	"encoding/json/jsontext"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestServerProxyLifecycle(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "sk-test-proxy")
	t.Setenv("TMPDIR", "/tmp") // a Unix socket path is at most 107 bytes
	probe, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := probe.Addr().(*net.TCPAddr).Port
	testutil.Close(t, probe)

	server, input, output, _ := startTestServer(t, `[]`)
	state := server.app.Config().StateDir
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	proxy := func(id, action string, changes map[string]jsontext.Value) map[string]any {
		return call(t, input, output, id, protocol.APIProxyCommand{Action: protocol.ProxyAction{Action: action, Changes: changes}})
	}
	changes := map[string]jsontext.Value{
		"api_proxy.port":           jsontext.Value(strconv.Itoa(port)),
		"api_proxy.provider_model": jsontext.Value(`"openai/gpt-5.1"`),
	}
	if got := result(t, proxy("1", "set", changes)); got["enabled"] != false || got["port"] != float64(port) {
		t.Fatal(got)
	}
	if got := result(t, proxy("2", "enable", nil)); got["enabled"] != true {
		t.Fatal(got)
	}
	key, err := os.ReadFile(ProxyKeyPath(state))
	if err != nil {
		t.Fatal(err)
	}
	request, _ := http.NewRequest("GET", "http://127.0.0.1:"+strconv.Itoa(port)+"/v1/models", nil)
	request.Header.Set("Authorization", "Bearer "+strings.TrimSpace(string(key)))
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(response.Body)
	testutil.Close(t, response.Body)
	if response.StatusCode != 200 || !strings.Contains(string(body), "gpt-5.1") {
		t.Fatal(response.Status, string(body))
	}
	if got := result(t, proxy("3", "log", nil)); got["view"] != "logs" || len(got["logs"].([]any)) != 1 {
		t.Fatal(got)
	}
	if got := proxy("4", "set", changes); got["error"] == nil {
		t.Fatal(got)
	}
	settings := result(t, call(t, input, output, "5", protocol.GetSettingsCommand{}))
	encoded, _ := protocol.Encode(settings)
	if !strings.Contains(string(encoded), `"source":"active listener"`) {
		t.Fatal(string(encoded))
	}
	update := protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{Changes: changes}}
	if got := call(t, input, output, "6", update); got["error"] == nil {
		t.Fatal(got)
	}
	if got := result(t, proxy("7", "disable", nil)); got["enabled"] != false {
		t.Fatal(got)
	}
	// A second start needs the released port, lock and socket.
	if got := result(t, proxy("8", "enable", nil)); got["enabled"] != true {
		t.Fatal(got)
	}
}
