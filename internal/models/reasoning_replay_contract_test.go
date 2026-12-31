package models

import (
	"bytes"
	"testing"
)

func TestReasoningOffMappingsOmitOnlyUnselectedValues(t *testing.T) {
	for _, test := range []struct {
		kind     Kind
		model    string
		explicit bool
	}{
		{OpenAI, "gpt-6-luna", true}, {OpenAI, "gpt-6-astra", false}, {OpenAI, "gpt-6.1-sol", false},
		{Codex, "gpt-5.6-luna", true},
	} {
		provider := httpContractProvider(t, test.kind, test.model)
		if err := provider.SetReasoning(nil); err != nil {
			t.Fatal(err)
		}
		if body := httpContractBody(t, provider, httpContractRequest(64)); body["reasoning"] != nil {
			t.Error("unselected reasoning became explicit off", test, body)
		}
		if test.explicit {
			body := httpContractBody(t, selectContractEffort(t, provider, EffortNone), httpContractRequest(64))
			if body["reasoning"].(map[string]any)["effort"] != "none" {
				t.Error("explicit off was omitted", test, body)
			}
		}
	}
	none := EffortNone
	if err := httpContractProvider(t, Codex, "gpt-6.1-sol").SetReasoning(&none); err == nil {
		t.Error("unsupported explicit off was accepted")
	}
	for _, model := range []string{"gpt-6-luna", "gpt-6-astra"} {
		provider, err := NewHTTPProvider(OpenAI, model, NewSecret(""), "https://example.com/v1/chat/completions", "")
		if err != nil {
			t.Fatal(err)
		}
		if body := httpContractBody(t, provider, httpContractRequest(64)); body["reasoning_effort"] != nil || body["thinking"] != nil {
			t.Error("default chat reasoning was not omitted", body)
		}
		if model == "gpt-6-luna" {
			body := httpContractBody(t, selectContractEffort(t, provider, EffortNone), httpContractRequest(64))
			if body["reasoning_effort"] != "none" || body["thinking"] != nil {
				t.Error("explicit chat off was not sent", body)
			}
		}
	}
}

func TestReasoningReplayRespectsProviderAndTraceOptOut(t *testing.T) {
	for _, disabled := range []bool{false, true} {
		for _, empty := range []bool{false, true} {
			reply := Reply{Text: "checking", Reasoning: "inspect the fixture first", ToolCalls: []ToolCall{
				{ID: "call-1", Name: "read", Arguments: []byte(`{"path":"fixture"}`)},
			}}
			if empty {
				reply.Reasoning = ""
			}
			request := httpContractRequest(64)
			request.Messages = []Message{UserMessage("hello"), AssistantMessage(reply, true), ToolMessage("call-1", "result", false)}
			provider := httpContractProvider(t, OpenCodeGo, "deepseek-v4.1-flash")
			plan := PlanFromDiscovery("deepseek-v4.1-flash", []string{"low", "high", "max"})
			provider.SetReasoningPlan(&plan)
			provider.NoReasoningReplay = disabled
			body := httpContractBody(t, provider, request)
			messages := body["messages"].([]any)
			for i, message := range messages {
				value := message.(map[string]any)["reasoning_content"]
				if i == 2 && !disabled && !empty {
					if value != "inspect the fixture first" || message.(map[string]any)["tool_calls"].([]any)[0].(map[string]any)["id"] != "call-1" {
						t.Error("reasoning replay lost tool pairing", body)
					}
				} else if value != nil {
					t.Error("reasoning leaked into another role or disabled trace", i, value)
				}
			}
			anthropic := httpContractProvider(t, Anthropic, "claude-opus-4-6")
			data, err := anthropic.Payload(request)
			if err != nil || bytes.Contains(data, []byte("reasoning_content")) {
				t.Error("Anthropic replayed chat reasoning", err, string(data))
			}
		}
	}
}

func TestSlimChatOmitsForeignProviderData(t *testing.T) {
	foreign := []string{
		`[{"type":"reasoning","encrypted_content":"private"}]`,
		`{"provider":"openai","model":"other","items":[{"encrypted_content":"private"}]}`,
	}
	for _, data := range foreign {
		reply := Reply{Text: "checking", ProviderData: []byte(data), ToolCalls: []ToolCall{
			{ID: "call-1", Name: "read", Arguments: []byte(`{"path":"fixture"}`)},
		}}
		request := httpContractRequest(64)
		request.Messages = []Message{UserMessage("hello"), AssistantMessage(reply, true), ToolMessage("call-1", "result", false)}
		provider := httpContractProvider(t, OpenCodeGo, "deepseek-v4.1-flash")
		provider.PiCompatibility = true
		body, err := provider.Payload(request)
		if err != nil {
			t.Fatal(err)
		}
		if bytes.Contains(body, []byte("private")) || !bytes.Contains(body, []byte(`"call-1"`)) || !bytes.Contains(body, []byte("checking")) {
			t.Error("unexpected body", string(body))
		}
		if string(request.Messages[1].ProviderData) != data {
			t.Error("history metadata changed")
		}
	}
}
