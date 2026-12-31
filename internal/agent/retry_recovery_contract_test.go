package agent

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"reflect"
	"strings"
	"testing"
	"testing/synctest"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestIdleRecoveryKeepsPrefixAndRequestContextOnce(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, provider := retryHarness(t, true, []retryOutcome{retryIdle(), retrySuccess()})
		h.turn.System = "constraint"
		h.turn.History = []models.Message{models.UserMessage("earlier constraint")}
		answer, err := h.run(t.Context())
		if err != nil || answer != failedText+"recovered" || len(provider.requests) != 2 || h.turn.History[len(h.turn.History)-1].Text != answer {
			t.Fatal(answer, err, len(provider.requests))
		}
		initial, resumed := provider.requests[0].Messages, provider.requests[1].Messages
		if !reflect.DeepEqual(initial, resumed[:len(initial)]) || resumed[len(initial)].Role != "assistant" || resumed[len(initial)].Text != failedText ||
			!strings.Contains(resumed[len(resumed)-1].Text, "Do not repeat completed actions") {
			t.Error("idle continuation lost context or prefix", resumed)
		}
		if len(assistantRows(t, h)) != 1 || count[protocol.ResponseDiscardedEvent](h.events) != 0 {
			t.Error("idle prefix repeated or discarded")
		}
		notices := 0
		for _, event := range h.events {
			if note, ok := event.(protocol.NoticeEvent); ok && strings.Contains(note.Message, "recovery 1/2") {
				notices++
			}
		}
		if notices != 1 {
			t.Error("missing idle notice", notices)
		}
	})
}

func TestIdleAndOrdinaryErrorsShareRetryBudget(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, provider := retryHarness(t, true, []retryOutcome{retryIdle(), retryFailure(), retryIdle()})
		_, err := h.run(t.Context())
		if err == nil || !strings.Contains(err.Error(), "stopped after 3 attempts") || len(provider.requests) != 3 {
			t.Fatal(err, len(provider.requests))
		}
		partials := assistantRows(t, h)
		if len(partials) != 1 || partials[0]["text"] != failedText+failedText {
			t.Error("failed transient prefix was kept or idle prefix lost", partials)
		}
	})
}

func TestIdleWithoutOutputAndWithoutRetryBudget(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, provider := retryHarness(t, false, []retryOutcome{retryIdle(), retrySuccess()})
		if _, err := h.run(t.Context()); err != nil || len(provider.requests) != 2 {
			t.Fatal(err, len(provider.requests))
		}
		initial, resumed := provider.requests[0].Messages, provider.requests[1].Messages
		if len(resumed) != len(initial)+1 || resumed[len(resumed)-1].Role != "user" {
			t.Error("idle continuation invented an assistant message", resumed)
		}
	})
	h, provider := retryHarness(t, true, []retryOutcome{retryIdle()})
	if err := h.agent.SetRetries(0); err != nil {
		t.Fatal(err)
	}
	if _, err := h.run(t.Context()); err == nil || !strings.Contains(err.Error(), "stopped after 1 attempts") || len(provider.requests) != 1 {
		t.Error("idle recovery ignored zero budget", err, len(provider.requests))
	}
}

func TestRepeatedIdleRetainsOnlyConfirmedPrefixes(t *testing.T) {
	for _, idle := range []bool{false, true} {
		synctest.Test(t, func(t *testing.T) {
			second, want, discarded := retryFailure(), failedText+"recovered", 1
			if idle {
				second, want, discarded = retryIdle(), failedText+failedText+"recovered", 0
			}
			h, provider := retryHarness(t, true, []retryOutcome{retryIdle(), second, retrySuccess()})
			answer, err := h.run(t.Context())
			if err != nil || answer != want || len(provider.requests) != 3 || h.turn.History[len(h.turn.History)-1].Text != want || count[protocol.ResponseDiscardedEvent](h.events) != discarded {
				t.Error(idle, answer, err, len(provider.requests))
			}
			for _, event := range h.events {
				if discard, ok := event.(protocol.ResponseDiscardedEvent); ok && discard.TextBytes != uint(len(failedText)) {
					t.Error(discard)
				}
			}
		})
	}
}

func TestIdlePrefixSurvivesNativeResponseReplay(t *testing.T) {
	const native = `[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"recovered"}]}]`
	for _, data := range []string{native, `{"provider":"open_ai","model":"fixture","items":` + native + `}`} {
		synctest.Test(t, func(t *testing.T) {
			reply := text("recovered")
			reply.ProviderData = jsontext.Value(data)
			h, _ := retryHarness(t, true, []retryOutcome{retryIdle(), {reply: reply}})
			if _, err := h.run(t.Context()); err != nil {
				t.Fatal(err)
			}
			var output any
			if err := json.Unmarshal(h.turn.History[len(h.turn.History)-1].ProviderData, &output); err != nil {
				t.Fatal(err)
			}
			if object, ok := output.(map[string]any); ok {
				output = object["items"]
			}
			items := output.([]any)
			var original []any
			if err := json.Unmarshal([]byte(native), &original); err != nil {
				t.Fatal(err)
			}
			if len(items) != 2 || !reflect.DeepEqual(items[1], original[0]) ||
				items[0].(map[string]any)["content"].([]any)[0].(map[string]any)["text"] != failedText {
				t.Error("native replay lost idle prefix", output)
			}
		})
	}
}

func TestCancellationDuringIdleRecoveryPersistsPrefix(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h, provider := retryHarness(t, true, []retryOutcome{retryIdle()})
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		_, err := runWithEventHook(ctx, h, func(event Event) {
			if note, ok := event.(protocol.NoticeEvent); ok && strings.Contains(note.Message, "recovery 1/2") {
				cancel()
			}
		})
		if err == nil || len(provider.requests) != 1 {
			t.Fatal(err, len(provider.requests))
		}
		partials := assistantRows(t, h)
		if len(partials) != 1 || partials[0]["text"] != failedText {
			t.Error("cancellation lost or repeated idle prefix", partials)
		}
	})
}

func TestMalformedToolFeedbackDoesNotReplayWrites(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		write := &testTool{name: "write", write: true}
		h, provider := retryHarness(t, true, []retryOutcome{
			{reply: calls(call("before", "write"))}, {err: &models.Error{Kind: models.IncompleteToolCall}},
			{reply: calls(call("repaired", "write"))}, retrySuccess(),
		}, write)
		answer, err := h.run(t.Context())
		if err != nil || answer != "recovered" || write.calls.Load() != 2 || len(provider.requests) != 4 {
			t.Fatal(answer, err, write.calls.Load(), len(provider.requests))
		}
		messages := provider.requests[2].Messages
		correction := messages[len(messages)-1]
		if correction.Role != "user" || !strings.Contains(correction.Text, "Reissue the needed calls with complete, valid JSON") {
			t.Error("missing repair feedback", correction)
		}
		completed := false
		for _, message := range messages {
			if message.ToolCallID != nil && *message.ToolCallID == "before" {
				completed = true
			}
		}
		if !completed || strings.Contains(string(mustEncode(provider.requests[2])), "failed answer") ||
			strings.Contains(string(mustEncode(h.turn.History)), "Reissue the needed calls") || strings.Contains(h.journal(), "failed answer") {
			t.Error("repair lost outcomes or leaked failed content")
		}
	})
}

func TestMalformedRecoveryHasOneCorrectionAndOneBudget(t *testing.T) {
	for _, retries := range []int{0, 2} {
		synctest.Test(t, func(t *testing.T) {
			outcomes := make([]retryOutcome, retries+1)
			for i := range outcomes {
				outcomes[i].err = &models.Error{Kind: models.IncompleteToolCall, Tool: &models.ToolArgumentDiagnostic{
					ArgumentBytes: 17, JSONEOF: true, ChatFragments: 2,
				}}
			}
			h, provider := retryHarness(t, false, outcomes)
			if err := h.agent.SetRetries(retries); err != nil {
				t.Fatal(err)
			}
			_, err := h.run(t.Context())
			if err == nil || !strings.Contains(err.Error(), "incomplete JSON tool arguments") || len(provider.requests) != retries+1 {
				t.Fatal(err, len(provider.requests))
			}
			failure := journalRows(t, h, "turn_failure")[0]["error"].(map[string]any)
			if source, ok := failure["source"].(map[string]any); ok {
				failure = source
			}
			arguments := failure["tool_arguments"].(map[string]any)
			if failure["kind"] != "incomplete_tool_call" || arguments["argument_bytes"] != float64(17) || arguments["chat_fragments"] != float64(2) || arguments["json_eof"] != true {
				t.Error(failure)
			}
			for _, request := range provider.requests[1:] {
				corrections := 0
				for _, message := range request.Messages {
					if strings.Contains(message.Text, "Reissue the needed calls") {
						corrections++
					}
				}
				if corrections != 1 {
					t.Error("repair correction repeated", corrections)
				}
			}
			if len(journalRows(t, h, "tool_outcome")) != 0 {
				t.Error("malformed response executed a streamed tool")
			}
		})
	}
}
