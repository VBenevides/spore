package models

// Client-facing reply and stream rendering for the three wire shapes. The
// shapes match the provider shapes that the adapters parse.

import (
	"errors"
	"strconv"
	"strings"
)

// Wire is the shape of a rendered reply.
type Wire uint8

// Wire shapes.
const (
	ChatWire Wire = iota
	ResponsesWire
	MessagesWire
)

const maxRenderedBytes = 8 << 20

func addSaturated(a, b uint64) uint64 {
	if a+b < a {
		return ^uint64(0)
	}
	return a + b
}

func openAIUsage(u Usage, responses bool) object {
	total := addSaturated(u.PromptTokens(), u.OutputTokens)
	cached := object{"cached_tokens": u.CacheReadTokens}
	if responses {
		return object{"input_tokens": u.PromptTokens(), "output_tokens": u.OutputTokens, "total_tokens": total,
			"input_tokens_details": cached, "output_tokens_details": object{"reasoning_tokens": 0}}
	}
	return object{"prompt_tokens": u.PromptTokens(), "completion_tokens": u.OutputTokens, "total_tokens": total,
		"prompt_tokens_details": cached}
}

func anthropicUsage(u Usage) object {
	return object{"input_tokens": u.InputTokens, "output_tokens": u.OutputTokens,
		"cache_read_input_tokens": u.CacheReadTokens, "cache_creation_input_tokens": u.CacheWriteTokens}
}

func stopReason(reply Reply, anthropic bool) string {
	pick := func(a, b string) string {
		if anthropic {
			return a
		}
		return b
	}
	switch {
	case reply.Truncated:
		return pick("max_tokens", "length")
	case len(reply.ToolCalls) > 0:
		return pick("tool_use", "tool_calls")
	}
	return pick("end_turn", "stop")
}

func outputItems(reply Reply, id string) []object {
	output := []object{}
	if reply.Text != "" {
		output = append(output, object{"id": "msg_" + id, "type": "message", "status": "completed", "role": "assistant",
			"content": []any{object{"type": "output_text", "text": reply.Text, "annotations": []any{}}}})
	}
	for i, call := range reply.ToolCalls {
		output = append(output, object{"id": "fc_" + id + "_" + strconv.Itoa(i), "type": "function_call",
			"status": "completed", "call_id": call.ID, "name": call.Name, "arguments": argumentText(call)})
	}
	return output
}

func functionCalls(reply Reply) []any {
	calls := []any{}
	for _, call := range reply.ToolCalls {
		calls = append(calls, object{"id": call.ID, "type": "function",
			"function": object{"name": call.Name, "arguments": argumentText(call)}})
	}
	return calls
}

// RenderReply renders one reply.
func RenderReply(wire Wire, reply Reply, model, id string, created uint64) map[string]any {
	switch wire {
	case ChatWire:
		var content any = reply.Text
		if reply.Text == "" && len(reply.ToolCalls) > 0 {
			content = nil
		}
		return object{"id": id, "object": "chat.completion", "created": created, "model": model,
			"choices": []any{object{"index": 0, "finish_reason": stopReason(reply, false),
				"message": object{"role": "assistant", "content": content, "tool_calls": functionCalls(reply)}}},
			"usage": openAIUsage(reply.Usage, false)}
	case ResponsesWire:
		status, details := "completed", any(nil)
		if reply.Truncated {
			status, details = "incomplete", object{"reason": "max_output_tokens"}
		}
		return object{"id": id, "object": "response", "created_at": created, "model": model, "status": status,
			"error": nil, "incomplete_details": details, "output": outputItems(reply, id),
			"usage": openAIUsage(reply.Usage, true)}
	}
	content := []any{}
	if reply.Text != "" {
		content = append(content, object{"type": "text", "text": reply.Text})
	}
	for _, call := range reply.ToolCalls {
		content = append(content, object{"type": "tool_use", "id": call.ID, "name": call.Name, "input": call.Arguments})
	}
	return object{"id": id, "type": "message", "role": "assistant", "model": model, "content": content,
		"stop_reason": stopReason(reply, true), "stop_sequence": nil, "usage": anthropicUsage(reply.Usage)}
}

// ReplyStream renders one streamed reply as server-sent events.
type ReplyStream struct {
	wire         Wire
	id, model    string
	created      uint64
	sequence     uint64
	text         strings.Builder
	includeUsage bool
}

// NewReplyStream returns a renderer. includeUsage adds the Chat usage chunk.
func NewReplyStream(wire Wire, id, model string, created uint64, includeUsage bool) *ReplyStream {
	return &ReplyStream{wire: wire, id: id, model: model, created: created, includeUsage: includeUsage}
}

func (s *ReplyStream) event(name string, v object) string {
	if s.wire == ResponsesWire {
		v["sequence_number"] = s.sequence
		s.sequence++
	}
	data := "data: " + string(mustEncode(v)) + "\n\n"
	if s.wire == ChatWire {
		return data
	}
	return "event: " + name + "\n" + data
}

// typed is an event whose type member is the event name.
func (s *ReplyStream) typed(name string, v object) string {
	v["type"] = name
	return s.event(name, v)
}

func (s *ReplyStream) chunk(choices []any) object {
	return object{"id": s.id, "object": "chat.completion.chunk", "created": s.created, "model": s.model, "choices": choices}
}

func (s *ReplyStream) delta(delta object, finish any) string {
	return s.event("", s.chunk([]any{object{"index": 0, "delta": delta, "finish_reason": finish}}))
}

// Start returns the opening events.
func (s *ReplyStream) Start() string {
	switch s.wire {
	case ChatWire:
		return s.delta(object{"role": "assistant", "content": ""}, nil)
	case ResponsesWire:
		v := RenderReply(s.wire, Reply{}, s.model, s.id, s.created)
		v["status"], v["usage"] = "in_progress", nil
		first := s.typed("response.created", object{"response": v})
		return first + s.typed("response.in_progress", object{"response": v})
	}
	message := RenderReply(s.wire, Reply{}, s.model, s.id, s.created)
	message["stop_reason"] = nil
	return s.typed("message_start", object{"message": message})
}

var errRenderedSize = errors.New("Provider output exceeds the size limit")

// Text returns the events of one text delta.
func (s *ReplyStream) Text(delta string) (string, error) {
	if s.text.Len()+len(delta) > maxRenderedBytes {
		return "", errRenderedSize
	}
	if delta == "" {
		return "", nil
	}
	first := s.text.Len() == 0
	s.text.WriteString(delta)
	out := ""
	switch s.wire {
	case ChatWire:
		return s.delta(object{"content": delta}, nil), nil
	case MessagesWire:
		if first {
			out = s.typed("content_block_start", object{"index": 0, "content_block": object{"type": "text", "text": ""}})
		}
		return out + s.typed("content_block_delta", object{"index": 0, "delta": object{"type": "text_delta", "text": delta}}), nil
	}
	item := "msg_" + s.id
	if first {
		out = s.typed("response.output_item.added", object{"output_index": 0, "item": object{"id": item,
			"type": "message", "role": "assistant", "status": "in_progress", "content": []any{}}})
		out += s.typed("response.content_part.added", object{"item_id": item, "output_index": 0, "content_index": 0,
			"part": object{"type": "output_text", "text": "", "annotations": []any{}}})
	}
	return out + s.typed("response.output_text.delta",
		object{"item_id": item, "output_index": 0, "content_index": 0, "delta": delta}), nil
}

// Finish returns the closing events.
func (s *ReplyStream) Finish(reply Reply) (string, error) {
	remaining, ok := strings.CutPrefix(reply.Text, s.text.String())
	if !ok {
		return "", errors.New("Provider output changed during streaming")
	}
	out, err := s.Text(remaining)
	if err != nil {
		return "", err
	}
	switch s.wire {
	case ChatWire:
		return out + s.finishChat(reply), nil
	case MessagesWire:
		return out + s.finishMessages(reply), nil
	}
	return out + s.finishResponses(reply), nil
}

func (s *ReplyStream) finishChat(reply Reply) string {
	var out strings.Builder
	for i, call := range functionCalls(reply) {
		item := call.(object)
		item["index"] = i
		out.WriteString(s.delta(object{"tool_calls": []any{item}}, nil))
	}
	out.WriteString(s.delta(object{}, stopReason(reply, false)))
	if s.includeUsage {
		v := s.chunk([]any{})
		v["usage"] = openAIUsage(reply.Usage, false)
		out.WriteString(s.event("", v))
	}
	out.WriteString("data: [DONE]\n\n")
	return out.String()
}

func (s *ReplyStream) finishMessages(reply Reply) string {
	var out strings.Builder
	index := 0
	stop := func() {
		out.WriteString(s.typed("content_block_stop", object{"index": index}))
		index++
	}
	if s.text.Len() > 0 {
		stop()
	}
	for _, call := range reply.ToolCalls {
		out.WriteString(s.typed("content_block_start", object{"index": index,
			"content_block": object{"type": "tool_use", "id": call.ID, "name": call.Name, "input": object{}}}))
		out.WriteString(s.typed("content_block_delta", object{"index": index,
			"delta": object{"type": "input_json_delta", "partial_json": argumentText(call)}}))
		stop()
	}
	out.WriteString(s.typed("message_delta", object{"usage": anthropicUsage(reply.Usage),
		"delta": object{"stop_reason": stopReason(reply, true), "stop_sequence": nil}}))
	out.WriteString(s.typed("message_stop", object{}))
	return out.String()
}

func (s *ReplyStream) finishResponses(reply Reply) string {
	var out strings.Builder
	for i, item := range outputItems(reply, s.id) {
		add := func(name string, v object) {
			v["output_index"] = i
			out.WriteString(s.typed(name, v))
		}
		if item["type"] == "message" {
			add("response.output_text.done", object{"item_id": item["id"], "content_index": 0, "text": s.text.String()})
			add("response.content_part.done", object{"item_id": item["id"], "content_index": 0, "part": item["content"].([]any)[0]})
		} else {
			start := object{}
			for key, v := range item {
				start[key] = v
			}
			start["status"], start["arguments"] = "in_progress", ""
			add("response.output_item.added", object{"item": start})
			add("response.function_call_arguments.delta", object{"item_id": item["id"], "delta": item["arguments"]})
			add("response.function_call_arguments.done", object{"item_id": item["id"], "arguments": item["arguments"]})
		}
		add("response.output_item.done", object{"item": item})
	}
	name := "response.completed"
	if reply.Truncated {
		name = "response.incomplete"
	}
	out.WriteString(s.typed(name, object{"response": RenderReply(s.wire, reply, s.model, s.id, s.created)}))
	return out.String()
}

// Error returns one error event.
func (s *ReplyStream) Error(message string) string {
	return s.typed("error", object{"error": object{"type": "api_error", "message": message}})
}
