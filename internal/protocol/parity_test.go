package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strings"
	"testing"
)

func TestTimerContract(t *testing.T) {
	for value, want := range map[uint64]string{0: "0", 999: "999", 1234: "1.2k", 15000: "15k", 1500000: "1.5M", 2000000: "2M", 1200000000: "1.2B", 2000000000: "2B"} {
		if got := CompactTokens(value); got != want {
			t.Error(value, got, want)
		}
	}
	for value, want := range map[uint64]string{0: "00h 00m 00s", 999: "00h 00m 00s", 3661999: "01h 01m 01s"} {
		if got := FormatElapsed(value); got != want {
			t.Error(value, got, want)
		}
	}
	for _, c := range []struct {
		tokens TimerTokens
		want   string
	}{{TimerTokens{}, ""}, {TimerTokens{1234, 12300}, "1.2k output tokens (+12.3k context tokens)"},
		{TimerTokens{900, -4100}, "900 output tokens (-4.1k context tokens)"}, {TimerTokens{12, 0}, "12 output tokens"}} {
		if got := c.tokens.Summary(); got != c.want {
			t.Error(got, c.want)
		}
	}
	if got := TimerBody(105000, TimerTokens{}); got != "Elapsed - 00h 01m 45s" {
		t.Error(got)
	}
	if got := TimerBody(105000, TimerTokens{2400, 18000}); got != "Elapsed - 00h 01m 45s · 2.4k output tokens (+18k context tokens)" {
		t.Error(got)
	}
}

func wireRequest(method, params string) (Request, error) {
	return DecodeRequest([]byte(fmt.Sprintf(`{"jsonrpc":"2.0","id":"1","method":%q,"params":%s}`, method, params)))
}

func TestSandboxBackendWireContract(t *testing.T) {
	for _, name := range []string{"none", "bubblewrap", "docker", "podman"} {
		request, err := wireRequest("set_sandbox", fmt.Sprintf(`{"backend":%q}`, name))
		if err != nil || request.Command.Method() != "set_sandbox" {
			t.Fatal(name, err)
		}
		encoded, err := Encode(request)
		if err != nil || !strings.Contains(string(encoded), `"backend":"`+name+`"`) {
			t.Fatal(string(encoded), err)
		}
	}
	for _, params := range []string{`{}`, `{"reset":true}`} {
		if _, err := wireRequest("set_sandbox", params); err != nil {
			t.Error(params, err)
		}
	}
	for _, params := range []string{`{"backend":"yolo"}`, `{"backend":""}`, `{"backend":"bubblewrap "}`, `{"backend":"Bubblewrap"}`, `{"backend":"none","reset":true}`} {
		if _, err := wireRequest("set_sandbox", params); err == nil {
			t.Error("accepted", params)
		}
	}
}

func TestExtensionInstallNamesAreClosed(t *testing.T) {
	for _, name := range []string{"typst", "ouro", "", "other", "Typst", "../ouro", "/bin/ouro", "https://example.com/installer"} {
		request, err := wireRequest("install_extension", fmt.Sprintf(`{"name":%q}`, name))
		valid := name == "typst" || name == "ouro"
		if (err == nil) != valid {
			t.Error(name, err)
		}
		if valid {
			encoded, err := Encode(request)
			if err != nil || !strings.Contains(string(encoded), `"name":"`+name+`"`) {
				t.Error(string(encoded), err)
			}
		}
	}
}

func settingChange(key, raw string) SettingsUpdate {
	return SettingsUpdate{Revision: 0, Changes: map[string]jsontext.Value{key: jsontext.Value(raw)}}
}

func TestDefaultRouteSettingsContract(t *testing.T) {
	for _, key := range DefaultModelKeys {
		for _, thinking := range []string{"null", `"none"`, `"low"`, `"high"`, `"max"`} {
			update := settingChange(key, `{"provider":"codex","model":"gpt-6.1-sol","thinking":`+thinking+`}`)
			if err := update.Validate(); err != nil {
				t.Fatal(key, thinking, err)
			}
			if keys := RestartKeys(update.Changes); !slices.Equal(keys, []string{key}) {
				t.Error(key, keys)
			}
		}
		if err := settingChange(key, "null").Validate(); err != nil {
			t.Error(key, err)
		}
	}
	long, err := json.Marshal(strings.Repeat("x", 257))
	if err != nil {
		t.Fatal(err)
	}
	for _, raw := range []string{`"codex/model"`, `[]`, `{"provider":"other","model":"model"}`, `{"provider":"codex","model":""}`,
		`{"provider":"codex","model":"bad\nmodel"}`, `{"provider":"codex","model":"model","thinking":"invalid"}`,
		`{"provider":"codex","model":"model","thinking":true}`, `{"provider":"codex","model":"model","credential":"not-allowed"}`,
		`{"provider":"codex","model":` + string(long) + `}`} {
		if err := settingChange(DefaultModelKeys[0], raw).Validate(); err == nil {
			t.Error("accepted", raw)
		}
	}
	if err := settingChange("default_models.fifth", `{"provider":"codex","model":"model"}`).Validate(); err == nil {
		t.Error("accepted unknown slot")
	}
}

func TestThinkingSettingsContract(t *testing.T) {
	for _, raw := range []string{`"none"`, `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`, `null`} {
		if err := settingChange("reasoning_effort", raw).Validate(); err != nil {
			t.Error(raw, err)
		}
	}
	for _, raw := range []string{`"invalid"`, `"off"`, `true`, `7`} {
		if err := settingChange("reasoning_effort", raw).Validate(); err == nil {
			t.Error("accepted", raw)
		}
	}
}
