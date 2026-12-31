package models

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
)

func streamContractValue(t *testing.T, data string) value {
	t.Helper()
	parsed, err := parseValue([]byte(data))
	if err != nil {
		t.Fatal(err)
	}
	return parsed
}

func streamContractAccept(t *testing.T, state *accumulator, kind Kind, data string) update {
	t.Helper()
	update, err := state.accept(kind, streamContractValue(t, data), httpContractRequest(64))
	if err != nil {
		t.Fatal(err)
	}
	return update
}

func TestTerminalRepliesAreAuthoritativeAndTruncationIsTyped(t *testing.T) {
	state := newAccumulator()
	state.reply.Text = "partial"
	streamContractAccept(t, state, Codex, `{"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"complete answer"}]}],"usage":{}}}`)
	if state.reply.Text != "complete answer" || state.reply.Truncated {
		t.Error(state.reply)
	}
	chat := newAccumulator()
	streamContractAccept(t, chat, OpenAI, `{"choices":[{"delta":{},"finish_reason":"length"}]}`)
	if !chat.finished || !chat.reply.Truncated || chat.reply.StopReason != "length" {
		t.Error(chat.reply)
	}
	anthropic := newAccumulator()
	streamContractAccept(t, anthropic, Anthropic, `{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}`)
	if !anthropic.reply.Truncated || anthropic.reply.StopReason != "max_tokens" {
		t.Error(anthropic.reply)
	}
	streamContractAccept(t, anthropic, Anthropic, `{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}`)
	if anthropic.reply.Truncated || anthropic.reply.Usage.OutputTokens != 4 {
		t.Error(anthropic.reply)
	}
	state = newAccumulator()
	streamContractAccept(t, state, Codex, `{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"partial"}]}],"usage":{"input_tokens":5,"output_tokens":2}}}`)
	if !state.finished || !state.reply.Truncated || state.reply.Text != "partial" || state.reply.StopReason != "max_output_tokens" || state.reply.Usage.InputTokens != 5 || state.reply.Usage.OutputTokens != 2 {
		t.Error(state.reply)
	}
	filtered := newAccumulator()
	_, err := filtered.accept(Codex, streamContractValue(t, `{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}}`), httpContractRequest(64))
	if err == nil || !strings.Contains(err.Error(), "content_filter") || filtered.reply.Truncated {
		t.Error("incomplete failure lost its reason or became truncation", err, filtered.reply)
	}
}

func TestProviderAndContextFailuresRemainTypedAndShowText(t *testing.T) {
	state := newAccumulator()
	_, err := state.accept(Codex, streamContractValue(t, `{"type":"response.failed","response":{"error":{"message":"secret provider body"}}}`), httpContractRequest(64))
	if err == nil || !strings.Contains(err.Error(), "secret provider body") {
		t.Error("provider failure lost its text", err)
	}
	for _, data := range []string{
		`{"error":{"code":"context_length_exceeded","message":"secret provider body"}}`,
		`{"error":{"type":"context_window_exceeded"}}`,
		`{"error":{"message":"This model's maximum context length is 8192 tokens"}}`,
		`{"detail":"prompt is too long: secret provider body"}`,
		`{"message":"input is too long; reduce the length of the messages"}`,
	} {
		if !contextLimit(streamContractValue(t, data)) {
			t.Error("context limit was not detected", data)
		}
	}
	for _, data := range []string{`{"error":{"code":"invalid_function_parameters","message":"bad schema"}}`, `{"error":{"code":"model_not_found","message":"missing model"}}`, `{"detail":"request rejected"}`} {
		if contextLimit(streamContractValue(t, data)) {
			t.Error("generic failure became a context limit", data)
		}
	}
	_, err = newAccumulator().accept(Anthropic, streamContractValue(t, `{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: secret provider body"}}`), httpContractRequest(64))
	var failure *Error
	if !errors.As(err, &failure) || !failure.IsContextLimit() || !strings.Contains(err.Error(), "secret provider body") {
		t.Error("streamed context failure lost its type or text", err)
	}
	wrapped := &Error{Kind: RetryExhausted, Attempts: 2, Source: ErrContextLimit}
	if !wrapped.IsContextLimit() || ProviderError("generic").IsContextLimit() {
		t.Error("retry wrapper lost context classification")
	}
	var decoder decoder
	if _, err := decoder.push([]byte("data: " + strings.Repeat("x", 1048577) + "\n\n")); err == nil {
		t.Error("single oversized complete event was admitted")
	}
}

func TestChatReadyToolsWaitForCompleteArguments(t *testing.T) {
	state := newAccumulator()
	first := streamContractAccept(t, state, OpenAI, `{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"search","arguments":"{\"path\":\".\","}}]}}]}`)
	if len(first.tools) != 0 {
		t.Error("partial call became ready")
	}
	second := streamContractAccept(t, state, OpenAI, `{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"query\":\"needle\"}"}}]},"finish_reason":"tool_calls"}]}`)
	if len(second.tools) != 1 || second.tools[0].ID != "call-1" || second.tools[0].Name != "search" || len(state.tools) != 1 ||
		!reflect.DeepEqual(rawJSON(second.tools[0].Arguments), rawJSON([]byte(`{"path":".","query":"needle"}`))) {
		t.Error(second, state.tools)
	}
	for _, reason := range []string{"length", "max_tokens", "tool_calls"} {
		state := newAccumulator()
		arguments := `{"path":"notes.txt","content":"partial`
		if reason == "tool_calls" {
			arguments = `{"path":`
		}
		fragment, _ := json.Marshal(arguments)
		streamContractAccept(t, state, OpenAI, fmt.Sprintf(`{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"write","arguments":%s}}]}}]}`, fragment))
		_, err := state.accept(OpenAI, streamContractValue(t, fmt.Sprintf(`{"choices":[{"delta":{},"finish_reason":%q}]}`, reason)), httpContractRequest(64))
		if err == nil {
			t.Fatal("incomplete arguments were accepted", reason)
		}
		if reason != "tool_calls" {
			if !strings.Contains(err.Error(), "model output was truncated while generating a tool call") || strings.Contains(err.Error(), "notes.txt") || strings.Contains(err.Error(), "partial") {
				t.Error(reason, err)
			}
		} else {
			var failure *Error
			want := &ToolArgumentDiagnostic{ArgumentBytes: 8, JSONLine: 1, JSONColumn: 8, JSONEOF: true, ChatFragments: 1, IDFields: 1, NameFields: 1, ArgumentFragments: 1}
			if !errors.As(err, &failure) || failure.Kind != IncompleteToolCall || !reflect.DeepEqual(failure.Tool, want) {
				t.Fatal(err, want)
			}
			diagnostic, marshalErr := json.Marshal(failure.Diagnostic())
			const expected = `{"kind":"incomplete_tool_call","tool_arguments":{"argument_bytes":8,"json_line":1,"json_column":8,"json_eof":true,"json_syntax":false,"complete_json_values":0,"chat_fragments":1,"unindexed_fragments":0,"id_fields":1,"name_fields":1,"argument_fragments":1}}`
			if marshalErr != nil || !reflect.DeepEqual(rawJSON(diagnostic), rawJSON([]byte(expected))) || strings.Contains(fmt.Sprintf("%#v %s", failure, diagnostic), "path") {
				t.Error("diagnostic shape changed or leaked arguments", marshalErr, string(diagnostic))
			}
		}
	}
}

func TestAnthropicReadyAndTruncatedToolsFinalizeOnce(t *testing.T) {
	state := newAccumulator()
	first := streamContractAccept(t, state, Anthropic, `{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call-1","name":"search","input":{}}}`)
	second := streamContractAccept(t, state, Anthropic, `{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\".\"}"}}`)
	third := streamContractAccept(t, state, Anthropic, `{"type":"content_block_stop","index":1}`)
	stop := streamContractAccept(t, state, Anthropic, `{"type":"message_stop"}`)
	if len(first.tools) != 0 || len(second.tools) != 0 || len(third.tools) != 1 || third.tools[0].ID != "call-1" || third.tools[0].Name != "search" ||
		!reflect.DeepEqual(rawJSON(third.tools[0].Arguments), rawJSON([]byte(`{"path":"."}`))) || len(stop.tools) != 0 {
		t.Error(first, second, third, stop)
	}
	state = newAccumulator()
	streamContractAccept(t, state, Anthropic, `{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call-1","name":"write","input":{}}}`)
	streamContractAccept(t, state, Anthropic, `{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"notes.txt\",\"content\":\"partial"}}`)
	streamContractAccept(t, state, Anthropic, `{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}`)
	_, err := state.accept(Anthropic, streamContractValue(t, `{"type":"message_stop"}`), httpContractRequest(64))
	if err == nil || !strings.Contains(err.Error(), "model output was truncated while generating a tool call") || strings.Contains(err.Error(), "notes.txt") {
		t.Error("truncated tool error was not actionable and private", err)
	}
}

func TestThinkingDeltasStaySeparateFromFinalSemantics(t *testing.T) {
	state := newAccumulator()
	update := streamContractAccept(t, state, OpenCodeGo, `{"choices":[{"delta":{"content":"answer","reasoning_content":"plan"}}]}`)
	if update.text != "answer" || update.reasoning != "plan" {
		t.Error(update)
	}
	streamContractAccept(t, state, OpenCodeGo, `{"choices":[{"delta":{},"finish_reason":"stop"}]}`)
	if !state.finished || len(state.reply.ToolCalls) != 0 || len(state.reply.ProviderData) != 0 {
		t.Error("reasoning changed final reply semantics", state.reply)
	}
	update = streamContractAccept(t, newAccumulator(), OpenCodeGo, `{"choices":[{"delta":{"content":"answer","reasoning_content":"thinking"}}]}`)
	if update.text != "answer" || update.reasoning != "thinking" {
		t.Error(update)
	}
	update = streamContractAccept(t, newAccumulator(), Anthropic, `{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"consider this"}}`)
	if update.text != "" || update.reasoning != "consider this" {
		t.Error(update)
	}
}

func TestCachedUsageIsNotCountedTwiceAcrossProtocols(t *testing.T) {
	for _, kind := range []Kind{Anthropic, Claude} {
		state := newAccumulator()
		streamContractAccept(t, state, kind, `{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0,"cache_creation_input_tokens":30,"cache_read_input_tokens":60}}}`)
		streamContractAccept(t, state, kind, `{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}`)
		usage := state.reply.Usage
		if usage.InputTokens != 10 || usage.CacheWriteTokens != 30 || usage.CacheReadTokens != 60 || usage.PromptTokens() != 100 || usage.OutputTokens != 5 {
			t.Error(kind, usage)
		}
	}
	for _, kind := range []Kind{OpenAI, Codex} {
		state := newAccumulator()
		data := `{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":60}}}`
		if kind == Codex {
			data = `{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":100,"output_tokens":5,"input_tokens_details":{"cached_tokens":60}}}}`
		}
		streamContractAccept(t, state, kind, data)
		usage := state.reply.Usage
		if !state.finished || usage.InputTokens != 40 || usage.CacheReadTokens != 60 || usage.PromptTokens() != 100 || usage.OutputTokens != 5 {
			t.Error(kind, usage)
		}
	}
	for _, kind := range []Kind{OpenAI, OpenCode, OpenCodeGo} {
		for _, test := range []struct {
			details string
			cached  uint64
		}{{"null", 60}, {`{"cached_tokens":0}`, 0}, {`{"cached_tokens":20}`, 20}} {
			state := newAccumulator()
			streamContractAccept(t, state, kind, `{"usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_cache_hit_tokens":60,"prompt_cache_miss_tokens":40,"prompt_tokens_details":`+test.details+`}}`)
			usage := state.reply.Usage
			if usage.CacheReadTokens != test.cached || usage.InputTokens != 100-test.cached || usage.PromptTokens() != 100 || usage.OutputTokens != 5 {
				t.Error(kind, test, usage)
			}
		}
	}
}
