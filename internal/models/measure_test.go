package models

import (
	"encoding/json/jsontext"
	"maps"
	"strconv"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// checkMeasures compares the cached sizes with a full recomputation.
func checkMeasures(t *testing.T, request Request) {
	t.Helper()
	content := request
	content.Messages = make([]Message, len(request.Messages))
	chars := map[string]uint64{
		"system_prompt_chars":   uint64(utf8.RuneCountInString(request.System)),
		"tool_definition_chars": 0, "tool_result_chars": 0, "other_context_chars": 0,
	}
	for _, tool := range request.Tools {
		chars["tool_definition_chars"] += uint64(utf8.RuneCount(mustEncode(tool)))
	}
	for i, message := range request.Messages {
		content.Messages[i] = message.content()
		key := "other_context_chars"
		if message.Role == "tool" {
			key = "tool_result_chars"
		}
		chars[key] += uint64(utf8.RuneCount(mustEncode(message)))
	}
	want := uint(len(mustEncode(content))+3)/4 + uint(len(request.Messages))*16
	for pass := range 2 { // the second pass reads the cache
		if got := request.EstimatedTokens(); got != want {
			t.Fatal(pass, "tokens", got, want)
		}
		if got, ok := request.CompositionChars(); !ok || !maps.Equal(got, chars) {
			t.Fatal(pass, "chars", got, chars)
		}
	}
}

func measureHistory() []Message {
	var out []Message
	body := strings.Repeat("a line of \"tool\" output\twith é and 𝄞\n", 20)
	for i := range 20 {
		id := "call-" + strconv.Itoa(i)
		out = append(out,
			UserMessage("question "+strconv.Itoa(i)),
			Message{Role: "assistant", ToolCalls: []ToolCall{{ID: id, Name: "read", Arguments: jsontext.Value(`{"path":"a/b.go","limit":10}`)}}},
			ToolMessage(id, id+body, false),
			AssistantText("answer "+strconv.Itoa(i)))
	}
	return out
}

func measureRequest(messages []Message) Request {
	return Request{System: "system é", Messages: messages, MaxOutputTokens: 100, Tools: []ToolDefinition{
		{Name: "read", Description: "Read.", Parameters: jsontext.Value(`{"type":"object","properties":{"path":{"type":"string"}}}`)},
	}}
}

// E1: each change of a measured message changes the key.
func TestMeasureFollowsAChangedMessage(t *testing.T) {
	messages := measureHistory()
	checkMeasures(t, measureRequest(messages))
	other := "other-id-that-is-longer"
	for name, change := range map[string]func(){
		"text":      func() { messages[2].Text = "[pruned]" },
		"role":      func() { messages[0].Role = "system" },
		"error":     func() { messages[2].IsError = true },
		"call id":   func() { messages[2].ToolCallID = &other },
		"no id":     func() { messages[2].ToolCallID = nil },
		"arguments": func() { copy(messages[1].ToolCalls[0].Arguments, `{"path":"a/b.go","limit":99}`) },
		"calls":     func() { messages[1].ToolCalls = append(messages[1].ToolCalls, messages[5].ToolCalls...) },
		"data":      func() { messages[3].ProviderData = jsontext.Value(`{"z":1,"a":"é"}`) },
		"same size": func() { copy(messages[3].ProviderData, `{"z":2,"a":"é"}`) },
	} {
		change()
		t.Log(name)
		checkMeasures(t, measureRequest(messages))
	}
}

// E2 and E3: a replaced history and new limits or tools give new sizes.
func TestMeasureFollowsAReplacedHistory(t *testing.T) {
	messages := measureHistory()
	checkMeasures(t, measureRequest(messages))
	checkMeasures(t, measureRequest(append([]Message{UserMessage("summary")}, messages[40:]...)))
	checkMeasures(t, measureRequest(messages[:8]))
	other := measureRequest(messages)
	other.System, other.Tools, other.MaxOutputTokens = "another model", nil, 32_000
	checkMeasures(t, other)
}

// E4: images and provider data keep the sizes and the request bytes.
func TestMeasureImagesAndProviderData(t *testing.T) {
	message := UserMessage("see")
	message.Images = []ImagePart{{MediaType: "image/png", Data: "iVBORw0KGgo="}}
	reply := AssistantText("ok")
	reply.ProviderData = jsontext.Value(`[{"type":"reasoning","encrypted_content":"abc","id":"1"}]`)
	request := measureRequest([]Message{message, reply})
	checkMeasures(t, request)
	before := mustEncode(request)
	request.EstimatedTokens()
	if after := mustEncode(request); string(after) != string(before) {
		t.Fatal("the request changed")
	}
	want, err := protocol.Canonical(before)
	if err != nil || string(want) != string(before) {
		t.Fatal("not in wire form", err)
	}
}

// E5: an empty history and one message.
func TestMeasureSmallHistories(t *testing.T) {
	checkMeasures(t, measureRequest(nil))
	checkMeasures(t, measureRequest([]Message{}))
	checkMeasures(t, measureRequest([]Message{UserMessage("")}))
}

func TestMeasureCacheIsBounded(t *testing.T) {
	for i := range measureEntries + 100 {
		UserMessage(strconv.Itoa(i)).Measure()
	}
	measured.Lock()
	defer measured.Unlock()
	if len(measured.sizes) > measureEntries {
		t.Fatal(len(measured.sizes))
	}
}

// The encoded length of a message equals the length of its wire form.
func TestEncodedLenOfAMessage(t *testing.T) {
	reply := AssistantText("é \x01 \"quoted\"")
	reply.ProviderData = jsontext.Value(`{"z":1.50,"a":"é"}`)
	for _, message := range append(measureHistory(), reply, UserMessage("")) {
		size, ok := message.EncodedLen()
		if !ok || size != len(mustEncode(message)) {
			t.Fatal(message, size, len(mustEncode(message)))
		}
	}
}

// A turn over a long history measures only its new content.
func BenchmarkMeasureUnchangedHistory(b *testing.B) {
	var messages []Message
	for range 10 {
		messages = append(messages, measureHistory()...)
	}
	request := measureRequest(messages)
	for b.Loop() {
		request.EstimatedTokens()
		request.CompositionChars()
	}
}
