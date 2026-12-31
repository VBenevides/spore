package models

import (
	"crypto/sha256"
	"encoding/json/jsontext"
	"fmt"
	"testing"
)

// payloadRoutes gives one provider for each request form.
func payloadRoutes(t testing.TB) map[string]*HTTPProvider {
	t.Helper()
	routes := map[string]*HTTPProvider{}
	add := func(name string, kind Kind, model, endpoint string, edit func(*HTTPProvider)) {
		p, err := NewHTTPProvider(kind, model, NewSecret("fixture"), endpoint, "account")
		if err != nil {
			t.Fatal(name, err)
		}
		if edit != nil {
			edit(p)
		}
		routes[name] = p
	}
	pi := func(p *HTTPProvider) { p.PiCompatibility = true }
	level := EffortHigh
	add("compatible", Compatible, "m", "http://127.0.0.1:1/v1/chat/completions", nil)
	add("compatible pi", Compatible, "m", "http://127.0.0.1:1/v1/chat/completions", pi)
	add("openai chat", OpenAI, "gpt-4o", "http://127.0.0.1:1/v1/chat/completions", nil)
	add("openai pi", OpenAI, "gpt-4o", "http://127.0.0.1:1/v1/chat/completions", pi)
	add("openai responses", OpenAI, "gpt-5.1", "http://127.0.0.1:1/v1/responses", nil)
	add("codex", Codex, "gpt-5.1-codex", "", nil)
	add("anthropic", Anthropic, "claude-sonnet-4-5", "", nil)
	add("claude", Claude, "claude-sonnet-4-5", "", pi)
	add("opencode pi", OpenCode, "m", "", pi)
	add("command code", CommandCode, "m", "", nil)
	add("command code generate", CommandCodeSub, "m", "", nil)
	add("deepseek replay", Compatible, "m", "http://127.0.0.1:1/v1/chat/completions", func(p *HTTPProvider) {
		p.SetReasoningPlan(&ReasoningPlan{Style: StyleDeepSeek})
		p.reasoning = &level
	})
	add("deepseek no replay", Compatible, "m", "http://127.0.0.1:1/v1/chat/completions", func(p *HTTPProvider) {
		p.SetReasoningPlan(&ReasoningPlan{Style: StyleDeepSeek})
		p.NoReasoningReplay = true
	})
	return routes
}

// payloadHistory covers each message shape that a route treats differently.
func payloadHistory() []Message {
	call := AssistantText("I will read it.\n\"quoted\" <&> \u2028")
	call.ToolCalls = []ToolCall{
		{ID: "c1", Name: "read", Arguments: jsontext.Value(`{"z":1.50,"a":{"y":[1e3,true,null],"b":"x"}}`)},
		{ID: "c2", Name: "bash", Arguments: jsontext.Value(`{}`)},
	}
	call.ProviderData = jsontext.Value(`{"provider":"openai","model":"gpt-5.1","items":[{"type":"reasoning","id":"r1"},{"type":"message","b":2,"a":1}],"spore_reasoning":"because"}`)
	empty := AssistantText("")
	empty.ProviderData = jsontext.Value(`{"spore_reasoning":"silent"}`)
	failed := ToolMessage("c2", "bad \xff bytes", true)
	return []Message{UserMessage("first"), call, ToolMessage("c1", "data", false), failed, empty,
		AssistantText("done"), UserMessage(""), UserMessage("second")}
}

func payloadRequest(messages []Message) Request {
	return Request{System: "system <prompt>", Messages: messages, MaxOutputTokens: 100,
		Tools: []ToolDefinition{{Name: "read", Description: "Read a file", Parameters: jsontext.Value(`{"type":"object","properties":{"messages":{"type":"string"}}}`)}}}
}

func imageHistory() []Message {
	source := "a.png"
	user := UserMessage("look")
	user.Images = []ImagePart{{MediaType: "image/png", Data: "iVBORw0KGgo=", Source: &source}}
	bare := UserMessage("")
	bare.Images = user.Images
	return []Message{user, AssistantText("seen"), bare}
}

func payloadBytes(t testing.TB, p *HTTPProvider, request Request) string {
	t.Helper()
	body, err := p.Payload(request)
	if err != nil {
		return "error: " + err.Error()
	}
	return string(body)
}

var goldenPayloads = map[string]string{
	"anthropic":             "b666b7f7facbf26b",
	"claude":                "5cbdcf9634fbe343",
	"codex":                 "d3318c0f524d897f",
	"command code generate": "245b1e6a7bead7ee",
	"command code":          "914d7afaeb9239b5",
	"compatible pi":         "0e5fe4cb3a034aa3",
	"compatible":            "9728c17ff78d5f50",
	"deepseek no replay":    "9728c17ff78d5f50",
	"deepseek replay":       "b493d19df061ae83",
	"openai chat":           "da38e055ec17e81d",
	"openai pi":             "25a3b257e0b702e8",
	"openai responses":      "dce3e128b9a605fe",
	"opencode pi":           "11da2165ede3bf1d",
}

// The digests pin the request bytes of the builder without a cache.
func TestPayloadBytesStayTheSame(t *testing.T) {
	for name, p := range payloadRoutes(t) {
		history := payloadHistory()
		var all string
		for _, messages := range [][]Message{nil, history[:1], history, imageHistory()} {
			// The second build reads what the first one kept.
			first := payloadBytes(t, p, payloadRequest(messages))
			if second := payloadBytes(t, p, payloadRequest(messages)); second != first {
				t.Fatalf("%s: second build differs\n%s\n%s", name, first, second)
			}
			all += first + "\n"
		}
		if digest := fmt.Sprintf("%x", sha256.Sum256([]byte(all)))[:16]; digest != goldenPayloads[name] {
			t.Errorf("%q: %q,", name, digest)
		}
	}
}
