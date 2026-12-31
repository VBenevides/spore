package agent

import (
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type sseServer struct {
	*httptest.Server
	mu       sync.Mutex
	replies  []string
	requests []string
}

// serveStreams answers each request with the next list of stream events.
func serveStreams(t *testing.T, replies ...[]string) *sseServer {
	t.Helper()
	s := &sseServer{}
	for _, events := range replies {
		var body strings.Builder
		for _, event := range events {
			body.WriteString("data: " + event + "\n\n")
		}
		s.replies = append(s.replies, body.String())
	}
	s.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		request, _ := io.ReadAll(r.Body)
		s.mu.Lock()
		defer s.mu.Unlock()
		s.requests = append(s.requests, string(request))
		if len(s.replies) == 0 {
			http.Error(w, "script exhausted", http.StatusServiceUnavailable)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		if _, err := io.WriteString(w, s.replies[0]); err != nil {
			t.Error(err)
		}
		s.replies = s.replies[1:]
	}))
	t.Cleanup(s.Close)
	return s
}

func (s *sseServer) sent() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.requests)
}

func httpHarness(t *testing.T, s *sseServer, kind models.Kind, path string, tools ...Tool) *harness {
	t.Helper()
	provider, err := models.NewHTTPProvider(kind, "test-model", models.NewSecret("fake"), s.URL+path, "")
	if err != nil {
		t.Fatal(err)
	}
	h := newHarness(t, nil, tools...)
	h.agent.provider = provider
	return h
}

// chatReply is one Chat Completions stream with one delta and a finish reason.
func chatReply(delta, finish, usage string) []string {
	return []string{
		`{"choices":[{"delta":` + delta + `,"finish_reason":null}]}`,
		`{"choices":[{"delta":{},"finish_reason":"` + finish + `"}],"usage":` + usage + `}`,
		"[DONE]",
	}
}

func assistantTexts(t *testing.T, h *harness) []string {
	t.Helper()
	var out []string
	for _, message := range assistantRows(t, h) {
		out = append(out, message["text"].(string))
	}
	return out
}

// usageTotals sums input, output, and cache read tokens of the events and of the
// journal. The two must agree.
func usageTotals(t *testing.T, h *harness) [3]uint64 {
	t.Helper()
	var events, journal [3]uint64
	for _, event := range h.events {
		if usage, ok := event.(protocol.UsageEvent); ok {
			events[0] += usage.InputTokens
			events[1] += usage.OutputTokens
			events[2] += usage.CacheReadTokens
		}
	}
	for _, row := range journalRows(t, h, "usage") {
		usage := row["usage"].(map[string]any)
		for i, key := range []string{"input_tokens", "output_tokens", "cache_read_tokens"} {
			value, _ := usage[key].(float64)
			journal[i] += uint64(value)
		}
	}
	if events != journal {
		t.Errorf("events %v, journal %v", events, journal)
	}
	return events
}

// payload decodes the messages of a request. Responses requests name them input.
func payload(t *testing.T, request string) []map[string]any {
	t.Helper()
	var body struct {
		Messages []map[string]any `json:"messages"`
		Input    []map[string]any `json:"input"`
	}
	if err := json.Unmarshal([]byte(request), &body); err != nil {
		t.Fatal(err)
	}
	return append(body.Messages, body.Input...)
}

const continueMarker = "Continue exactly where"

func TestLengthFinishGetsOneContinuation(t *testing.T) {
	anthropic := func(delta, stop string, output string) []string {
		return []string{
			`{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":1}}}`,
			`{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"` + delta + `"}}`,
			`{"type":"message_delta","delta":{"stop_reason":"` + stop + `"},"usage":{"output_tokens":` + output + `}}`,
			`{"type":"message_stop"}`,
		}
	}
	for _, test := range []struct {
		name    string
		kind    models.Kind
		path    string
		replies [][]string
		first   string
		answer  string
		usage   [3]uint64
	}{
		{"chat", models.OpenAI, "/v1/chat/completions", [][]string{
			chatReply(`{"content":"Hello "}`, "length", `{"prompt_tokens":10,"completion_tokens":2}`),
			chatReply(`{"content":"world"}`, "stop", `{"prompt_tokens":7,"completion_tokens":1}`),
		}, "Hello ", "Hello world", [3]uint64{17, 3, 0}},
		{"anthropic", models.Anthropic, "/v1/messages", [][]string{
			anthropic("Alpha", "max_tokens", "2"),
			anthropic(" Beta", "end_turn", "1"),
		}, "Alpha", "Alpha Beta", [3]uint64{10, 3, 2}},
		{"responses", models.OpenAI, "/v1/responses", [][]string{
			{
				`{"type":"response.output_text.delta","delta":"One"}`,
				`{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"One"}]}],"usage":{"input_tokens":4,"output_tokens":2}}}`,
			},
			{
				`{"type":"response.output_text.delta","delta":" two"}`,
				`{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":" two"}]}],"usage":{"input_tokens":6,"output_tokens":1}}}`,
			},
		}, "One", "One two", [3]uint64{10, 3, 0}},
	} {
		t.Run(test.name, func(t *testing.T) {
			s := serveStreams(t, test.replies...)
			h := httpHarness(t, s, test.kind, test.path)
			answer, err := h.run(t.Context())
			requests := s.sent()
			if err != nil || answer != test.answer || len(requests) != 2 {
				t.Fatal(answer, err, len(requests))
			}
			messages := payload(t, requests[1])
			previous, last := messages[len(messages)-2], messages[len(messages)-1]
			if previous["role"] != "assistant" || last["role"] != "user" ||
				!strings.Contains(string(mustEncode(previous["content"])), `"`+test.first+`"`) ||
				!strings.Contains(string(mustEncode(last["content"])), continueMarker) {
				t.Error(requests[1])
			}
			var users []string
			for _, row := range journalRows(t, h, "message") {
				if message := row["message"].(map[string]any); message["role"] == "user" {
					users = append(users, message["text"].(string))
				}
			}
			if !slices.Equal(users, []string{"work"}) || !slices.Equal(assistantTexts(t, h), []string{test.answer}) || len(journalRows(t, h, "truncated")) != 0 {
				t.Error(h.journal())
			}
			if got := usageTotals(t, h); got != test.usage {
				t.Error(got)
			}
		})
	}
}

func truncation(t *testing.T, h *harness, continuations float64, exhausted bool) {
	t.Helper()
	rows := journalRows(t, h, "truncated")
	if len(rows) != 1 || rows[0]["continuations"] != continuations || rows[0]["exhausted"] != exhausted {
		t.Error(rows)
	}
}

func TestTruncatedStreamedToolCallIsNotContinued(t *testing.T) {
	s := serveStreams(t,
		chatReply(`{"content":"plan","tool_calls":[{"index":0,"id":"call-1","function":{"name":"count","arguments":"{}"}}]}`, "length", `{"prompt_tokens":3,"completion_tokens":1}`),
		chatReply(`{"content":"done"}`, "stop", `{"prompt_tokens":4,"completion_tokens":1}`))
	tool := &testTool{name: "count", write: true}
	h := httpHarness(t, s, models.OpenAI, "/v1/chat/completions", tool)
	answer, err := h.run(t.Context())
	requests := s.sent()
	if err != nil || answer != "done" || len(requests) != 2 || tool.calls.Load() != 0 {
		t.Fatal(answer, err, len(requests))
	}
	if strings.Contains(requests[1], continueMarker) || !slices.ContainsFunc(payload(t, requests[1]), func(m map[string]any) bool {
		text, _ := m["content"].(string)
		return m["role"] == "tool" && strings.Contains(text, "arguments may be truncated")
	}) {
		t.Error(requests[1])
	}
	if got := assistantTexts(t, h); !slices.Equal(got, []string{"plan", "done"}) {
		t.Error(got)
	}
	truncation(t, h, 0, false)
}

func TestContinuationBudgetAndProgress(t *testing.T) {
	cut := func(delta string) []string { return chatReply(delta, "length", `{}`) }
	for _, test := range []struct {
		name          string
		replies       [][]string
		saved         string
		continuations float64
	}{
		{"budget", [][]string{cut(`{"content":"a"}`), cut(`{"content":"b"}`), cut(`{"content":"c"}`)}, "abc", 2},
		{"repeated", [][]string{cut(`{"content":"same"}`), cut(`{"content":"same"}`)}, "same", 1},
	} {
		t.Run(test.name, func(t *testing.T) {
			s := serveStreams(t, test.replies...)
			h := httpHarness(t, s, models.OpenAI, "/v1/chat/completions")
			_, err := h.run(t.Context())
			if !errors.Is(err, ErrIncompleteResponse) || len(s.sent()) != len(test.replies) {
				t.Fatal(err, len(s.sent()))
			}
			if final := finished(t, h.events); final.Status != "failed" || !strings.Contains(final.Text, "incomplete") {
				t.Errorf("%+v", final)
			}
			if got := assistantTexts(t, h); !slices.Equal(got, []string{test.saved}) {
				t.Error(got)
			}
			truncation(t, h, test.continuations, true)
		})
	}
	t.Run("empty", func(t *testing.T) {
		empty := []string{`{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{}}`, "[DONE]"}
		s := serveStreams(t, empty, empty, empty)
		h := httpHarness(t, s, models.OpenAI, "/v1/chat/completions")
		_, err := h.run(t.Context())
		var failure *models.Error
		if !errors.As(err, &failure) || failure.Kind != models.RetryExhausted || failure.Attempts != 3 || len(s.sent()) != 3 {
			t.Fatal(err, len(s.sent()))
		}
		if len(assistantRows(t, h)) != 0 || len(journalRows(t, h, "truncated")) != 0 {
			t.Error(h.journal())
		}
	})
}

type cancelOnReply struct {
	*models.Scripted
	cancel context.CancelFunc
	calls  int
}

func (p *cancelOnReply) Stream(context.Context, models.Request, chan<- models.Event) (models.Reply, error) {
	p.calls++
	p.cancel()
	return models.Reply{Text: "partial", StopReason: "length", Truncated: true, Usage: models.Usage{InputTokens: 3, OutputTokens: 1}}, nil
}

func TestCancelAfterTruncatedReplyStartsNoContinuation(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	h := newHarness(t, nil)
	provider := &cancelOnReply{Scripted: models.NewScripted(nil), cancel: cancel}
	h.agent.provider = provider
	_, err := h.run(ctx)
	if err == nil || provider.calls != 1 || len(assistantRows(t, h)) != 0 || finished(t, h.events).Status != "cancelled" {
		t.Error(err, provider.calls, h.journal())
	}
}

func TestProviderErrorBodyIsShown(t *testing.T) {
	s := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "continuation rejection detail", http.StatusUnauthorized)
	}))
	defer s.Close()
	h := httpHarness(t, &sseServer{Server: s}, models.OpenAI, "/v1/chat/completions")
	_, err := h.run(t.Context())
	if err == nil || !strings.HasSuffix(err.Error(), "HTTP 401: continuation rejection detail") ||
		!strings.Contains(h.journal(), "continuation rejection detail") {
		t.Error(err)
	}
}
