package protocol

import (
	"encoding/json/v2"
	"reflect"
	"strings"
	"testing"
)

func TestWireFrameVersionAndLargeUnicode(t *testing.T) {
	for _, frame := range []string{"not json", `{"jsonrpc":"1.0","id":"1","method":"state"}`, strings.Repeat(" ", 1048577)} {
		if _, err := DecodeRequest([]byte(frame)); err == nil {
			t.Error("accepted invalid frame of length", len(frame))
		}
	}
	request, err := DecodeRequest([]byte(`{"jsonrpc":"2.0","id":"1","method":"state"}`))
	if err != nil || request.ID != "1" {
		t.Fatal(request, err)
	}
	if _, err := wireRequest("initialize", `{"version":2}`); err == nil || !strings.Contains(err.Error(), "unsupported protocol version") {
		t.Error(err)
	}
	text := strings.Repeat("ação 🦀\n\"quoted\"\\", 100000)
	params, err := json.Marshal(map[string]string{"text": text})
	if err != nil || len(params) <= 1048576 {
		t.Fatal(len(params), err)
	}
	request, err = wireRequest("prompt", string(params))
	if err != nil {
		t.Fatal(err)
	}
	encoded, err := Encode(request)
	if err != nil {
		t.Fatal(err)
	}
	var actual struct {
		Params struct {
			Text string `json:"text"`
		} `json:"params"`
	}
	if err := json.Unmarshal(encoded, &actual); err != nil || actual.Params.Text != text {
		t.Error("lost large Unicode prompt", err)
	}
	ids := NewRequestIDs(2)
	for _, c := range []struct {
		id string
		ok bool
	}{{"a", true}, {"a", false}, {"b", true}, {"c", false}} {
		if err := ids.Reserve(c.id); (err == nil) != c.ok {
			t.Error(c, err)
		}
	}
}

func TestWireCommandBoundaries(t *testing.T) {
	clean, err := DecodeRequest([]byte(`{"jsonrpc":"2.0","id":"clean","method":"clean_storage"}`))
	if err != nil || clean.Command.Method() != "clean_storage" {
		t.Fatal(clean, err)
	}
	for _, c := range []struct{ method, params string }{
		{"list_jobs", `{}`}, {"list_jobs", `{"session":"session-one"}`},
		{"list_agents", `{"session":"session-one"}`}, {"agent_detail", `{"session":"session-one","agent":"agent-0123456789abcdef"}`},
		{"btw", `{"text":"What changed here?"}`}, {"btw", `{"text":"And now?","session":"side-one"}`},
		{"request", `{"text":"Add an export command"}`},
	} {
		request, err := wireRequest(c.method, c.params)
		if err != nil || request.Command.Method() != c.method {
			t.Fatal(c, err)
		}
		encoded, err := Encode(request)
		if err != nil {
			t.Fatal(err)
		}
		var value struct {
			Params map[string]any `json:"params"`
		}
		if err := json.Unmarshal(encoded, &value); err != nil {
			t.Fatal(err)
		}
		var params map[string]any
		if err := json.Unmarshal([]byte(c.params), &params); err != nil {
			t.Fatal(err)
		}
		for key, want := range params {
			if value.Params[key] != want {
				t.Error(c.method, key, value.Params[key], want)
			}
		}
		if c.method == "btw" && params["session"] == nil && value.Params["session"] != nil {
			t.Error("absent side session gained a value")
		}
	}
	for _, c := range []struct{ method, params string }{
		{"list_jobs", `{"session":"../escape"}`}, {"list_agents", `{"session":""}`},
		{"agent_detail", `{"session":"session-one","agent":"../escape"}`}, {"agent_detail", `{"session":"session/one","agent":"agent-one"}`},
	} {
		if _, err := wireRequest(c.method, c.params); err == nil {
			t.Error("accepted invalid identity", c)
		}
	}
	for _, method := range []string{"btw", "request"} {
		for _, text := range []string{"x", strings.Repeat("x", 262144), "", "   \n\t", "before\x00after", strings.Repeat("x", 262145)} {
			encoded, err := json.Marshal(map[string]string{"text": text})
			if err != nil {
				t.Fatal(err)
			}
			valid := text == "x" || len(text) == 262144
			if _, err := wireRequest(method, string(encoded)); (err == nil) != valid {
				t.Error(method, len(text), err)
			}
		}
	}
	for _, session := range []string{"", "bad/session", strings.Repeat("x", 81)} {
		encoded, err := json.Marshal(map[string]string{"text": "side question", "session": session})
		if err != nil {
			t.Fatal(err)
		}
		if _, err := wireRequest("btw", string(encoded)); err == nil {
			t.Error("accepted side session", session)
		}
	}
}

func TestApprovalAndUsageWireCompatibility(t *testing.T) {
	var approval ApprovalRequest
	wire := `{"session":"s","id":"i","name":"write","arguments":{"path":"p"},"risk":"low","reasons":["r"],"operations":["o"],"generation":3,"new_field":true}`
	if err := Decode([]byte(wire), &approval); err != nil {
		t.Fatal(err)
	}
	encoded, err := Encode(approval)
	if err != nil {
		t.Fatal(err)
	}
	var actual map[string]any
	if err := json.Unmarshal(encoded, &actual); err != nil || actual["session"] != "s" || actual["generation"] != float64(3) || actual["new_field"] != true || actual["arguments"].(map[string]any)["path"] != "p" {
		t.Error(string(encoded), err)
	}
	var event Event
	if err := Decode([]byte(`{"sequence":1,"turn_id":"turn","event":"usage","data":{"input_tokens":5,"output_tokens":2}}`), &event); err != nil {
		t.Fatal(err)
	}
	usage, ok := event.Kind.(UsageEvent)
	if !ok || usage.InputTokens != 5 || usage.OutputTokens != 2 || usage.CacheReadTokens != 0 || usage.CacheWriteTokens != 0 {
		t.Fatal(event)
	}
	usage.InputTokens, usage.OutputTokens, usage.CacheReadTokens, usage.CacheWriteTokens = 10, 3, 4, 1
	event.Kind = usage
	encoded, err = Encode(event)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(encoded), `"cache_read_tokens":4`) || !strings.Contains(string(encoded), `"cache_write_tokens":1`) {
		t.Error(string(encoded))
	}
}

func checkWireRoundTrip[T any](t *testing.T, wire string) {
	t.Helper()
	var value T
	if err := Decode([]byte(wire), &value); err != nil {
		t.Fatal(err)
	}
	encoded, err := Encode(value)
	if err != nil {
		t.Fatal(err)
	}
	var again T
	if err := Decode(encoded, &again); err != nil || !reflect.DeepEqual(value, again) {
		t.Error(string(encoded), err)
	}
}

func TestJobAgentAndPageWireContract(t *testing.T) {
	checkWireRoundTrip[JobEntry](t, `{"session_id":"session-one","id":"build","kind":"job","status":"succeeded","exit_code":0,"command":"cargo test","started_at":10,"finished_at":12}`)
	checkWireRoundTrip[AgentSummary](t, `{"session_id":"session-one","id":"agent-0123456789abcdef","task":"inspect the tree","status":"completed","started_at":20,"finished_at":21,"output":"observed","output_truncated":false,"error":null}`)
	checkWireRoundTrip[AgentMessage](t, `{"role":"tool","text":"read src/lib.rs","tool":"read","is_error":false}`)
	for _, detached := range []bool{false, true} {
		wire := `{"prompt_id":2,"index":0,"archived":false,"favorite":true}`
		if detached {
			wire = `{"prompt_id":2,"index":0,"archived":false,"favorite":false,"detached":true}`
		}
		var page Page
		if err := Decode([]byte(wire), &page); err != nil || page.Detached != detached {
			t.Error(page, err)
		}
	}
}

func TestSnapshotPreservesWireShapeAndDefaults(t *testing.T) {
	wire := `{"session":"2026-11-25-1","state_dir":"/home/u/.spore","workspace":"/home/u/project","mode":"exec","permission_mode":null,"approval_policy":"lax","route_role":"primary","page_count":4,"page":{"index":3,"prompt_id":4},"usage":{"input_tokens":10,"output_tokens":20,"cache_read_tokens":1,"cache_write_tokens":2,"prompt_tokens":13},"quota":null,"raw_history_bytes":512,"history_entries":9,"snapshot_truncated":false,"read_only_host":false,"mode_locked":false,"auto_resumed":true,"adhd":false,"tools":["read","bash"]}`
	value := SnapshotFromJSON([]byte(wire))
	if value.Session != "2026-11-25-1" || value.PageCount != 4 || value.Usage.PromptTokens != 13 || string(value.Extra["permission_mode"]) != "null" {
		t.Fatal(value)
	}
	if string(value.Extra["page"]) != `{"index":3,"prompt_id":4}` {
		t.Error(string(value.Extra["page"]))
	}
	encoded, err := Encode(value)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := Canonical(encoded)
	want, _ := Canonical([]byte(wire))
	if string(got) != string(want) {
		t.Error(string(got), string(want))
	}
	value = SnapshotFromJSON([]byte(`{"session":"s"}`))
	if value.Session != "s" || value.PageCount != 0 || value.Usage != (UsageTotals{}) || value.ReadOnlyHost || len(value.Extra) != 0 {
		t.Error(value)
	}
	value = SnapshotFromJSON([]byte(`{"session":5,"page_count":2}`))
	if value.Session != "" || string(value.Extra["session"]) != "5" || string(value.Extra["page_count"]) != "2" {
		t.Error(value)
	}
	var transcript Transcript
	transcript.Delta("turn", "hel")
	transcript.Delta("turn", "lo")
	transcript.Finish("turn", "hello")
	transcript.Delta("turn", "stale")
	if text, _ := transcript.Text("turn"); text != "hello" {
		t.Error(text)
	}
}
