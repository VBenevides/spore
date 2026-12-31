package server

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"net"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestProxyCompatibilitySelectsTheServedFamilies(t *testing.T) {
	openai, anthropic := protocol.FamilyOpenAI, protocol.FamilyAnthropic
	for _, tc := range []struct {
		compatibility protocol.Compatibility
		family        protocol.Family
		path          string
		status        int
	}{
		{protocol.CompatibilityAuto, openai, "/v1/chat/completions", 400},
		{protocol.CompatibilityAuto, openai, "/v1/responses", 400},
		{protocol.CompatibilityAuto, anthropic, "/v1/chat/completions", 404},
		{protocol.CompatibilityAuto, anthropic, "/v1/responses", 404},
		{protocol.CompatibilityAuto, anthropic, "/v1/messages", 400},
		{protocol.CompatibilityAuto, anthropic, "/v1/messages/count_tokens", 400},
		{protocol.CompatibilityAuto, openai, "/v1/messages", 404},
		{protocol.CompatibilityAnthropic, openai, "/v1/messages", 400},
		{protocol.CompatibilityAnthropic, openai, "/v1/responses", 404},
		{protocol.CompatibilityOpenAI, anthropic, "/v1/responses", 400},
		{protocol.CompatibilityOpenAI, anthropic, "/v1/messages", 404},
		{protocol.CompatibilityBoth, openai, "/v1/messages", 400},
	} {
		config := protocol.DefaultProxyConfig()
		config.Compatibility = tc.compatibility
		config.ProviderModel = map[protocol.Family]string{openai: "openai/model", anthropic: "claude/model"}[tc.family]
		handler := adapterHandler(config, func() (models.Provider, error) { return &mockProvider{}, nil })
		// An empty request reaches a served endpoint and fails there.
		response := adapterCall(handler, tc.path, jsontext.Value("{}"))
		if response.status != tc.status {
			t.Error(tc.compatibility, tc.family, tc.path, response.status, responseText(t, response))
		}
	}
}

func TestProxyFamiliesAndSavedCompatibility(t *testing.T) {
	for provider, family := range map[string]protocol.Family{"codex": protocol.FamilyOpenAI, "openai": protocol.FamilyOpenAI,
		"claude": protocol.FamilyAnthropic, "anthropic": protocol.FamilyAnthropic, "opencode": protocol.FamilyOpenAI} {
		if protocol.FamilyOf(provider) != family {
			t.Error(provider)
		}
	}
	if protocol.RouteFamily("claude/claude-sonnet-4-5") != protocol.FamilyAnthropic ||
		protocol.RouteFamily("codex/gpt-5.4") != protocol.FamilyOpenAI || protocol.RouteFamily("current") != protocol.FamilyOpenAI {
		t.Error("route family")
	}
	for text, want := range map[string]protocol.Compatibility{
		`{"chat_completions":true,"responses":true,"messages":true}`:    protocol.CompatibilityBoth,
		`{"chat_completions":true,"responses":false,"messages":false}`:  protocol.CompatibilityOpenAI,
		`{"chat_completions":false,"responses":false,"messages":true}`:  protocol.CompatibilityAnthropic,
		`{"chat_completions":false,"responses":false,"messages":false}`: protocol.CompatibilityAuto,
		`{}`: protocol.CompatibilityAuto,
		`{"compatibility":"anthropic","messages":true}`: protocol.CompatibilityAnthropic,
	} {
		var config protocol.ProxyConfig
		if err := json.Unmarshal([]byte(text), &config); err != nil || config.Compatibility != want {
			t.Error(text, config.Compatibility, err)
		}
	}
	saved, err := json.Marshal(protocol.DefaultProxyConfig())
	if err != nil || strings.Contains(string(saved), "messages") {
		t.Fatal(string(saved), err)
	}
	var config protocol.ProxyConfig
	if json.Unmarshal([]byte(`{"streaming":true}`), &config) == nil {
		t.Fatal("an unknown key loaded")
	}
	var old protocol.ProxyConfig
	if err := json.Unmarshal([]byte(`{"port":9001,"provider_model":"current"}`), &old); err != nil || old.ReasoningLevel != "default" {
		t.Fatal(old, err)
	}
	for _, level := range protocol.ReasoningChoices {
		config := protocol.DefaultProxyConfig()
		config.ReasoningLevel = level
		data, err := json.Marshal(config)
		var back protocol.ProxyConfig
		if err == nil {
			err = json.Unmarshal(data, &back)
		}
		if err != nil || back != config || config.Validate() != nil {
			t.Error(level, back, err)
		}
	}
}

func TestExplicitProxyReasoningLevelIsChecked(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "sk-test-proxy")
	config := liveRouteConfig(t)
	kind, model := models.OpenAI, "gpt-4.1"
	config.Provider, config.Model = &kind, &model
	// This model has no reasoning. An explicit level must not be ignored.
	config.APIProxy.ReasoningLevel = "high"
	for _, route := range []string{"current", "openai/gpt-4.1"} {
		config.APIProxy.ProviderModel = route
		if _, _, err := harness.ProxyRoute(config); err == nil {
			t.Error("accepted", route)
		}
	}
	config.APIProxy.ReasoningLevel = "default"
	if _, _, err := harness.ProxyRoute(config); err != nil {
		t.Fatal(err)
	}
}

func TestProxyBusyPortAndSavedValues(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "sk-test-proxy")
	t.Setenv("TMPDIR", "/tmp")
	busy, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := busy.Addr().(*net.TCPAddr).Port
	server, input, output, _ := startTestServer(t, `[]`)
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	proxy := func(id, action string, changes map[string]jsontext.Value) map[string]any {
		return call(t, input, output, id, protocol.APIProxyCommand{Action: protocol.ProxyAction{Action: action, Changes: changes}})
	}
	result(t, proxy("set", "set", map[string]jsontext.Value{
		"api_proxy.port":           jsontext.Value(strconv.Itoa(port)),
		"api_proxy.provider_model": jsontext.Value(`"openai/gpt-5.1"`),
	}))
	if saved, err := harness.LoadConfig(harness.ConfigPath(server.app.Config().StateDir)); err != nil || int(saved.APIProxy.Port) != port {
		t.Fatal(saved.APIProxy.Port, err)
	}
	if got := errorText(proxy("busy", "enable", nil)); !strings.Contains(got, "in use") {
		t.Fatal(got)
	}
	testutil.Close(t, busy)
	result(t, proxy("enable", "enable", nil))
	if got := result(t, proxy("twice", "enable", nil)); got["enabled"] != true || got["port"] != float64(port) ||
		got["active_configuration"].(map[string]any)["port"] != float64(port) {
		t.Fatal(got)
	}
	// A saved value that differs from the running listener stays visible.
	state := server.app.Config().StateDir
	store := harness.NewSettingsStore(filepath.Join(state, "settings.json"))
	saved, err := store.Load()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := store.Apply(protocol.SettingsUpdate{Revision: saved.Revision,
		Changes: map[string]jsontext.Value{"api_proxy.compatibility": jsontext.Value(`"anthropic"`)}}); err != nil {
		t.Fatal(err)
	}
	rows := map[string]map[string]any{}
	for _, value := range result(t, call(t, input, output, "settings", protocol.GetSettingsCommand{}))["entries"].([]any) {
		row := value.(map[string]any)
		rows[row["key"].(string)] = row
	}
	compatibility, portRow := rows["api_proxy.compatibility"], rows["api_proxy.port"]
	if rows["api_proxy.enabled"]["value"] != true || compatibility["value"] != "auto" ||
		!strings.Contains(compatibility["source"].(string), "saved value differs") ||
		portRow["value"] != float64(port) || !strings.Contains(portRow["restriction"].(string), "Disable") {
		t.Fatal(rows["api_proxy.enabled"], compatibility, portRow)
	}
	result(t, proxy("disable", "disable", nil))
	result(t, proxy("again", "disable", nil))
	if got := result(t, proxy("status", "status", nil)); got["enabled"] != false || got["active_configuration"] != nil {
		t.Fatal(got)
	}
	free, err := net.Listen("tcp4", "127.0.0.1:"+strconv.Itoa(port))
	if err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, free)
}

func TestListenerBodyLimitFollowsTheConfiguration(t *testing.T) {
	config := protocol.DefaultProxyConfig()
	for _, bytes := range []uint64{2 * 1024 * 1024, protocol.MaxBodyBytes} {
		config.MaxBodyBytes = bytes
		if got := LimitsFromConfig(config).BodyBytes; uint64(got) != bytes {
			t.Fatal(got, bytes)
		}
	}
}

func TestAdapterClientPreferencesAndTokenCount(t *testing.T) {
	handler, provider := adapterSetup(t, false)
	for path, body := range map[string]string{
		"/v1/chat/completions": `{"messages":[{"role":"user","content":"hi"}],"temperature":0.2,"top_p":0.9}`,
		"/v1/responses":        `{"input":"hi","temperature":0.2,"top_p":0.9}`,
		"/v1/messages":         `{"max_tokens":128,"messages":[{"role":"user","content":"hi"}],"temperature":0.2,"top_p":0.9}`,
	} {
		if response := adapterCall(handler, path, jsontext.Value(body)); response.status == 400 {
			t.Fatal(path, responseText(t, response))
		}
	}
	if len(provider.requests) != 3 {
		t.Fatal("requests:", len(provider.requests))
	}
	provider.requests = nil
	refused := adapterCall(handler, "/v1/responses", jsontext.Value(`{"input":"hi","logprobs":true}`))
	if refused.status != 400 || !strings.Contains(responseText(t, refused), "Unsupported request field: logprobs") {
		t.Fatal(refused.status)
	}
	count := func(body string) (int, string) {
		response := adapterCall(handler, "/v1/messages/count_tokens", jsontext.Value(body))
		return response.status, responseText(t, response)
	}
	body := `{"messages":[{"role":"user","content":"count this text please"}]}`
	status, first := count(body)
	var value struct {
		Tokens uint64 `json:"input_tokens"`
	}
	if status != 200 || json.Unmarshal([]byte(first), &value) != nil || value.Tokens == 0 {
		t.Fatal(status, first)
	}
	if _, second := count(body); second != first {
		t.Fatal(first, second)
	}
	for _, bad := range []string{`{"messages":[{"role":"user","content":[{"type":"image","source":{}}]}]}`, `{"messages":[]}`} {
		if status, text := count(bad); status != 400 {
			t.Fatal(bad, status, text)
		}
	}
	if len(provider.requests) != 0 {
		t.Fatal("a refused or counted request reached the provider")
	}
}
