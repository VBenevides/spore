package models

import (
	"encoding/json/jsontext"
	"fmt"
	"hash/fnv"
	"net/url"
	"runtime"
	"slices"
	"strings"
)

// object is one JSON object of a request body.
type object = map[string]any

const claudeSystem = "You are Claude Code, Anthropic's official CLI for Claude."

var ephemeral = object{"type": "ephemeral"}

// Payload builds the request body of the route.
func (p *HTTPProvider) Payload(request Request) (jsontext.Value, error) {
	body, err := p.payload(request)
	if err != nil {
		return nil, err
	}
	return encodeBody(body), nil
}

func (p *HTTPProvider) payload(request Request) (object, error) {
	if err := request.CheckImages(); err != nil {
		return nil, err
	}
	if request.HasImages() && !p.SupportsImages() {
		return nil, invalidRequest("the selected route does not accept image input; select a route that supports images")
	}
	if slices.ContainsFunc(request.Messages, func(m Message) bool { return len(m.Images) > 0 && m.ToolCallID != nil }) {
		return nil, invalidRequest("images are not permitted on tool-result messages")
	}
	anthropic := p.kind == Anthropic || p.kind == Claude
	if p.PiCompatibility && !p.responses && !anthropic && !p.usesGenerate() {
		// Another route's replay data stays in history but is not sent: the
		// builder reads only the reasoning key.
		return p.piChatPayload(request), nil
	}
	switch {
	case p.kind.IsCommandCode():
		if !p.usesGenerate() {
			return p.chatPayload(request), nil
		}
		return p.commandCodePayload(request), nil
	case anthropic:
		return p.anthropicPayload(request), nil
	case p.kind != Codex && !p.responses:
		return p.chatPayload(request), nil
	}
	return p.responsesPayload(request)
}

func providerData(m Message) value {
	if len(m.ProviderData) == 0 {
		return value{}
	}
	data, err := parseValue(m.ProviderData)
	if err != nil {
		return value{}
	}
	return data
}

// usesGenerate selects the Command Code Generate protocol. API-key routes use
// Chat Completions when the endpoint names it.
func (p *HTTPProvider) usesGenerate() bool {
	return p.kind.IsCommandCode() && (p.kind == CommandCodeSub ||
		!strings.HasSuffix(trimmedPath(p.endpoint), "/chat/completions"))
}

func trimmedPath(endpoint *url.URL) string { return strings.TrimRight(endpoint.EscapedPath(), "/") }

func dataURL(image ImagePart) string { return "data:" + image.MediaType + ";base64," + image.Data }

func (p *HTTPProvider) replayedReasoning(m Message) (string, bool) {
	deepSeek := p.plan != nil && p.plan.Style == StyleDeepSeek
	commandCodeChat := p.kind == CommandCode && !p.usesGenerate()
	if m.Role != "assistant" || p.NoReasoningReplay || !deepSeek && !commandCodeChat {
		return "", false
	}
	return providerData(m).get(SporeReasoningKey).str()
}

func (p *HTTPProvider) chatMessage(m Message) object {
	item := object{"role": m.Role, "content": m.Text}
	if len(m.Images) > 0 {
		parts := []any{}
		if m.Text != "" {
			parts = append(parts, object{"type": "text", "text": m.Text})
		}
		for index, image := range m.Images {
			parts = append(parts, object{"type": "text", "text": imageSourceText(image, index)})
			parts = append(parts, object{"type": "image_url", "image_url": object{"url": dataURL(image)}})
		}
		item["content"] = parts
	}
	if m.ToolCallID != nil {
		item["tool_call_id"] = *m.ToolCallID
	}
	if len(m.ToolCalls) > 0 {
		calls := []any{}
		for _, call := range m.ToolCalls {
			calls = append(calls, object{"id": call.ID, "type": "function",
				"function": object{"name": call.Name, "arguments": argumentText(call)}})
		}
		item["tool_calls"] = calls
	}
	if reasoning, ok := p.replayedReasoning(m); ok {
		item["reasoning_content"] = reasoning
	}
	return item
}

// argumentText is the compact JSON text of the call arguments.
func argumentText(call ToolCall) string {
	return string(mustEncode(call.Arguments))
}

func (p *HTTPProvider) chatPayload(request Request) object {
	messages := p.messageList(chatItems)
	messages.add(object{"role": "system", "content": request.System})
	for _, m := range request.Messages {
		_ = messages.message(m, "", func() ([]any, error) { return []any{p.chatMessage(m)}, nil })
	}
	return p.chatBody(request, messages.encoded())
}

func (p *HTTPProvider) chatBody(request Request, messages encodedList) object {
	tools := []any{}
	for _, tool := range request.Tools {
		tools = append(tools, object{"type": "function", "function": object{
			"name": tool.Name, "description": tool.Description, "parameters": tool.Parameters}})
	}
	body := object{"model": p.model.ID, "messages": messages, "stream": true}
	if p.kind == OpenAI {
		body["prompt_cache_key"] = p.cacheRoutingKey(request)
		body["max_completion_tokens"] = request.MaxOutputTokens
		body["stream_options"] = object{"include_usage": true}
		body["tools"] = tools
	} else {
		body["max_tokens"] = request.MaxOutputTokens
		if len(tools) > 0 {
			body["tools"] = tools
		}
	}
	if p.kind == CommandCode {
		body["stream_options"] = object{"include_usage": true}
	}
	p.chatReasoning(body)
	return body
}

func (p *HTTPProvider) piChatPayload(request Request) object {
	messages := p.messageList(piItems)
	system := object{"role": "system", "content": request.System}
	if p.kind == OpenAI {
		system["role"] = "developer"
	}
	messages.add(system)
	for _, m := range request.Messages {
		_ = messages.message(m, "", func() ([]any, error) { return []any{p.piChatMessage(m)}, nil })
	}
	body := p.chatBody(request, messages.encoded())
	delete(body, "prompt_cache_key")
	// OpenCode accepts max_tokens. The other routes use max_completion_tokens.
	if p.kind != OpenCode && p.kind != OpenCodeGo {
		delete(body, "max_tokens")
		body["max_completion_tokens"] = request.MaxOutputTokens
	}
	body["stream_options"] = object{"include_usage": true}
	body["store"] = false
	if len(request.Tools) == 0 {
		delete(body, "tools")
	}
	return body
}

func (p *HTTPProvider) piChatMessage(m Message) object {
	item := p.chatMessage(m)
	if m.Role == "user" && len(m.Images) == 0 {
		item["content"] = []any{object{"type": "text", "text": m.Text}}
	}
	if m.Role == "assistant" {
		if m.Text == "" {
			item["content"] = nil
		}
		if reasoning, ok := providerData(m).get(SporeReasoningKey).str(); ok && !p.NoReasoningReplay {
			item["reasoning_content"] = reasoning
		}
	}
	return item
}

// selectedReasoning is the provider value of the configured level.
func (p *HTTPProvider) selectedReasoning() (string, bool) {
	if p.plan == nil || p.reasoning == nil {
		return "", false
	}
	return p.plan.Wire(*p.reasoning)
}

func (p *HTTPProvider) chatReasoning(body object) {
	if p.plan == nil || p.reasoning == nil {
		return
	}
	level, ok := p.selectedReasoning()
	switch p.plan.Style {
	case StyleChat:
	case StyleDeepSeek:
		if *p.reasoning == EffortNone {
			if !p.plan.OffOmitted() {
				body["thinking"] = object{"type": "disabled"}
			}
			return
		}
		body["thinking"] = object{"type": "enabled"}
	default:
		return
	}
	if p.plan.SupportsReasoningEffort && ok {
		body["reasoning_effort"] = level
	}
}

func (p *HTTPProvider) commandCodeMessages(request Request) encodedList {
	toolNames := map[string]string{}
	list := p.messageList(generateItems)
	for _, m := range request.Messages {
		name := ""
		switch m.Role {
		case "assistant":
			for _, call := range m.ToolCalls {
				toolNames[call.ID] = call.Name
			}
		case "tool":
			id := ""
			if m.ToolCallID != nil {
				id = *m.ToolCallID
			}
			var ok bool
			if name, ok = toolNames[id]; !ok {
				name = "unknown"
			}
		}
		_ = list.message(m, name, func() ([]any, error) { return []any{commandCodeMessage(m, name)}, nil })
	}
	return list.encoded()
}

// commandCodeMessage is one message. name is the tool of a tool result.
func commandCodeMessage(m Message, name string) object {
	content := []any{}
	switch m.Role {
	case "assistant":
		if reasoning := providerData(m).get(SporeReasoningKey).text(); reasoning != "" {
			content = append(content, object{"type": "reasoning", "text": reasoning})
		}
		if m.Text != "" {
			content = append(content, object{"type": "text", "text": m.Text})
		}
		for _, call := range m.ToolCalls {
			content = append(content, object{"type": "tool-call", "toolCallId": call.ID,
				"toolName": call.Name, "input": call.Arguments})
		}
		return object{"role": "assistant", "content": content}
	case "tool":
		id := ""
		if m.ToolCallID != nil {
			id = *m.ToolCallID
		}
		return object{"role": "tool", "content": []any{object{"type": "tool-result",
			"toolCallId": id, "toolName": name, "output": object{"type": "text", "value": m.Text}}}}
	}
	if m.Text != "" || len(m.Images) == 0 {
		content = append(content, object{"type": "text", "text": m.Text})
	}
	for index, image := range m.Images {
		content = append(content, object{"type": "text", "text": imageSourceText(image, index)})
		content = append(content, object{"type": "image", "image": dataURL(image), "mimeType": image.MediaType})
	}
	return object{"role": "user", "content": content}
}

// environment is the platform name that the Rust client sends.
func environment() string {
	if runtime.GOOS == "darwin" {
		return "macos"
	}
	return runtime.GOOS
}

func (p *HTTPProvider) commandCodePayload(request Request) object {
	tools := []any{}
	for _, tool := range request.Tools {
		tools = append(tools, object{"name": tool.Name, "description": tool.Description, "input_schema": tool.Parameters})
	}
	params := object{"model": p.model.ID, "messages": p.commandCodeMessages(request), "tools": tools,
		"system": request.System, "max_tokens": request.MaxOutputTokens, "stream": true}
	if level, ok := p.selectedReasoning(); ok {
		params["reasoning_effort"] = level
	}
	return object{
		"config": object{"workingDir": "", "date": "", "environment": environment(), "structure": []any{},
			"isGitRepo": false, "currentBranch": "", "mainBranch": "", "gitStatus": "", "recentCommits": []any{}},
		"memory": nil, "taste": nil, "skills": nil, "permissionMode": "standard", "params": params,
	}
}

func (p *HTTPProvider) toolName(name string) string {
	if p.kind == Claude {
		switch name {
		case "read", "write", "edit", "bash":
			return strings.ToUpper(name[:1]) + name[1:]
		}
	}
	return name
}

func (p *HTTPProvider) anthropicMessage(m Message) object {
	content := []any{}
	if m.ToolCallID != nil {
		content = append(content, object{"type": "tool_result", "tool_use_id": *m.ToolCallID,
			"content": m.Text, "is_error": m.IsError})
	} else {
		for index, image := range m.Images {
			content = append(content, object{"type": "text", "text": imageSourceText(image, index)})
			content = append(content, object{"type": "image", "source": object{
				"type": "base64", "media_type": image.MediaType, "data": image.Data}})
		}
		if m.Text != "" {
			content = append(content, object{"type": "text", "text": m.Text})
		}
		for _, call := range m.ToolCalls {
			content = append(content, object{"type": "tool_use", "id": call.ID,
				"name": p.toolName(call.Name), "input": call.Arguments})
		}
	}
	role := "user"
	if m.Role == "assistant" {
		role = "assistant"
	}
	return object{"role": role, "content": content}
}

func (p *HTTPProvider) anthropicPayload(request Request) object {
	system := []any{}
	if p.kind == Claude {
		system = append(system, object{"type": "text", "text": claudeSystem})
	}
	last := object{"type": "text", "text": request.System}
	system = append(system, last)
	// The system breakpoint also covers the tools before it.
	if request.System != "" {
		last["cache_control"] = ephemeral
	}
	list := p.messageList(anthropicItems)
	// The screen is not in the next request, so the cache marker goes before it.
	marked := len(request.Messages) - 1
	if marked > 0 && request.Messages[marked].Text == ScreenNote {
		marked--
	}
	for i, m := range request.Messages {
		if i != marked {
			_ = list.message(m, "", func() ([]any, error) { return []any{p.anthropicMessage(m)}, nil })
			continue
		}
		// The marked message holds the cache marker, which then moves on.
		item := p.anthropicMessage(m)
		if content := item["content"].([]any); len(content) > 0 {
			content[len(content)-1].(object)["cache_control"] = ephemeral
		}
		list.add(item)
	}
	tools := []any{}
	for _, tool := range request.Tools {
		tools = append(tools, object{"name": p.toolName(tool.Name), "description": tool.Description,
			"input_schema": tool.Parameters})
	}
	body := object{"model": p.model.ID, "system": system, "messages": list.encoded(),
		"max_tokens": request.MaxOutputTokens, "stream": true, "tools": tools}
	p.anthropicReasoning(body, request)
	return body
}

func (p *HTTPProvider) anthropicReasoning(body object, request Request) {
	if p.plan == nil || p.reasoning == nil {
		return
	}
	style := p.plan.Style
	if style != StyleAnthropicAdaptive && style != StyleAnthropicBudget {
		return
	}
	switch {
	case *p.reasoning == EffortNone:
		if !p.plan.OffOmitted() {
			body["thinking"] = object{"type": "disabled"}
		}
	case style == StyleAnthropicAdaptive:
		body["thinking"] = object{"type": "adaptive", "display": "summarized"}
		if level, ok := p.selectedReasoning(); ok {
			body["output_config"] = object{"effort": level}
		}
	default:
		budget, adjusted := p.thinkingBudget(*p.reasoning, request.MaxOutputTokens)
		body["thinking"] = object{"type": "enabled", "budget_tokens": budget, "display": "summarized"}
		body["max_tokens"] = adjusted
	}
}

// thinkingBudget returns the budget and the output limit that must cover it.
func (p *HTTPProvider) thinkingBudget(effort ReasoningEffort, maxOutput uint) (uint, uint) {
	budget := uint(16384)
	switch effort {
	case EffortNone, EffortMinimal:
		budget = 1024
	case EffortLow:
		budget = 2048
	case EffortMedium:
		budget = 8192
	}
	adjusted := maxOutput + budget
	if adjusted < maxOutput {
		adjusted = ^uint(0)
	}
	adjusted = min(adjusted, p.model.OutputTokens)
	if adjusted <= budget {
		budget = min(budget, max(adjusted, 1024)-1024)
	}
	if budget == 0 {
		budget = 1024
	}
	return budget, adjusted
}

// replayItems returns the provider items of an assistant message when they
// belong to this route.
func (p *HTTPProvider) replayItems(m Message) ([]value, bool) {
	if m.Role != "assistant" || len(m.ProviderData) == 0 {
		return nil, false
	}
	data := providerData(m)
	if items, ok := data.array(); ok && p.kind == Codex {
		return items, true
	}
	name, _ := p.kind.MarshalText()
	provider, isText := data.get("provider").str()
	model, hasModel := data.get("model").str()
	if isText && provider == string(name) && hasModel && model == p.model.ID {
		return data.get("items").array()
	}
	return nil, false
}

func responsesMessage(m Message, input []any) ([]any, error) {
	if m.ToolCallID != nil {
		return append(input, object{"type": "function_call_output", "call_id": *m.ToolCallID, "output": m.Text}), nil
	}
	if len(m.Images) > 0 {
		if m.Role != "user" {
			return nil, invalidRequest("images are only permitted on user messages")
		}
		content := []any{}
		if m.Text != "" {
			content = append(content, object{"type": "input_text", "text": m.Text})
		}
		for index, image := range m.Images {
			content = append(content, object{"type": "input_text", "text": imageSourceText(image, index)})
			content = append(content, object{"type": "input_image", "image_url": dataURL(image)})
		}
		input = append(input, object{"role": m.Role, "content": content})
	} else if m.Text != "" {
		kind := "input_text"
		if m.Role == "assistant" {
			kind = "output_text"
		}
		input = append(input, object{"role": m.Role, "content": []any{object{"type": kind, "text": m.Text}}})
	}
	for _, call := range m.ToolCalls {
		input = append(input, object{"type": "function_call", "call_id": call.ID, "name": call.Name,
			"arguments": argumentText(call)})
	}
	return input, nil
}

func (p *HTTPProvider) responsesPayload(request Request) (object, error) {
	input := p.messageList(responsesItems)
	for _, m := range request.Messages {
		err := input.message(m, "", func() ([]any, error) {
			if items, ok := p.replayItems(m); ok {
				out := make([]any, len(items))
				for i, item := range items {
					out[i] = item.x
				}
				return out, nil
			}
			return responsesMessage(m, nil)
		})
		if err != nil {
			return nil, err
		}
	}
	tools := []any{}
	for _, tool := range request.Tools {
		tools = append(tools, object{"type": "function", "name": tool.Name, "description": tool.Description,
			"parameters": tool.Parameters, "strict": false})
	}
	body := object{"model": p.model.ID, "instructions": request.System, "input": input.encoded(), "store": false,
		"stream": true, "include": []string{"reasoning.encrypted_content"}, "tools": tools}
	if p.kind == OpenAI || p.kind == Codex {
		body["prompt_cache_key"] = p.cacheRoutingKey(request)
	}
	if p.kind == OpenAI {
		body["max_output_tokens"] = request.MaxOutputTokens
	}
	if level, ok := p.selectedReasoning(); ok {
		body["reasoning"] = object{"effort": level}
	}
	return body, nil
}

// cacheRoutingKey pins cache routing before pruning or checkpoints can change
// the first messages.
func (p *HTTPProvider) cacheRoutingKey(request Request) string {
	p.CacheRouting.once.Do(func() { p.CacheRouting.key = p.sessionID(request) })
	return p.CacheRouting.key
}

// sessionID is the routing identity of a conversation. It never uses a secret.
func (p *HTTPProvider) sessionID(request Request) string {
	hash := fnv.New64a()
	add := func(text string) {
		hash.Write([]byte(text))
		hash.Write([]byte{0})
	}
	add(p.model.ID)
	for _, m := range request.Messages[:min(len(request.Messages), 2)] {
		add(m.Text)
	}
	return fmt.Sprintf("spore-%016x", hash.Sum64())
}
