package models

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
)

func contractChatFragment(t *testing.T, state *accumulator, fragment map[string]any) {
	t.Helper()
	body := map[string]any{"choices": []any{map[string]any{"delta": map[string]any{"tool_calls": []any{fragment}}}}}
	data, err := json.Marshal(body)
	if err != nil {
		t.Fatal(err)
	}
	streamContractAccept(t, state, CommandCode, string(data))
}

func TestMalformedToolDiagnosticsCountFramingWithoutProviderText(t *testing.T) {
	type field struct {
		present bool
		value   any
	}
	for _, index := range []field{{false, nil}, {true, nil}, {true, false}, {true, 0}} {
		for _, identity := range []field{{false, nil}, {true, nil}, {true, false}, {true, "private-id"}} {
			state := newAccumulator()
			streamContractAccept(t, state, CommandCode, `{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"private-base","function":{"name":"write"}}]}}]}`)
			for _, arguments := range []string{`{"private-key":"private-value"}`, `{}`} {
				function := map[string]any{"arguments": arguments}
				fragment := map[string]any{"function": function}
				if index.present {
					fragment["index"] = index.value
				}
				if identity.present {
					fragment["id"], function["name"] = identity.value, identity.value
				}
				contractChatFragment(t, state, fragment)
			}
			_, err := state.accept(CommandCode, streamContractValue(t, `{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}`), httpContractRequest(64))
			var failure *Error
			if !errors.As(err, &failure) || failure.Kind != IncompleteToolCall || failure.Tool == nil || !failure.CanRetry() || len(state.reply.ToolCalls) != 0 {
				t.Fatal("malformed arguments were accepted or lost diagnostics", err)
			}
			details := failure.Tool
			unindexed, identities := uint(2), uint(1)
			if index.present && index.value == 0 {
				unindexed = 0
			}
			if identity.present && identity.value == "private-id" {
				identities = 3
			}
			if details.CompleteJSONValues != 2 || details.ChatFragments != 3 || details.ArgumentFragments != 2 || details.UnindexedFragments != unindexed ||
				details.IDFields != identities || details.NameFields != identities || details.JSONEOF || !details.JSONSyntax {
				t.Error(index, identity, details)
			}
			if strings.Contains(fmt.Sprintf("%#v %v %v", failure, failure, failure.Diagnostic()), "private") {
				t.Error("diagnostics retained provider text")
			}
		}
	}
}

func TestIndependentUnicodeToolFragmentsPreserveFalsyArguments(t *testing.T) {
	state := newAccumulator()
	arguments := []string{`{"value":false,"n":0,"empty":"","text":"é"}`, `{"value":null}`}
	for index, arguments := range arguments {
		for part, character := range []rune(arguments) {
			function := map[string]any{"arguments": string(character)}
			fragment := map[string]any{"index": index, "function": function}
			if part == 0 {
				fragment["id"], function["name"] = fmt.Sprintf("call-%d", index), "read"
			}
			contractChatFragment(t, state, fragment)
		}
	}
	ready := streamContractAccept(t, state, CommandCode, `{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}`)
	if len(ready.tools) != 2 {
		t.Fatal("independent calls were merged or lost", ready)
	}
	for i, call := range ready.tools {
		if call.ID != fmt.Sprintf("call-%d", i) || !reflect.DeepEqual(rawJSON(call.Arguments), rawJSON([]byte(arguments[i]))) {
			t.Error(i, call)
		}
	}
}
