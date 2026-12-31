package models

import (
	"bytes"
	"encoding/json/jsontext"
	"errors"
	"io"
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const truncatedToolCall = "model output was truncated while generating a tool call; the tool was not executed. " +
	"Retry with smaller content or split the write/edit into smaller calls."

// decoder splits a server-sent event stream into data payloads. The result does
// not depend on the chunk boundaries.
type decoder struct {
	buffer []byte
	// scanned counts bytes of the unfinished line that have no newline.
	scanned   int
	data      []string
	dataBytes int
}

var errEventSize = ProviderError("SSE event exceeds 1 MiB")

func (d *decoder) push(chunk []byte) ([]string, error) {
	d.buffer = append(d.buffer, chunk...)
	var events []string
	consumed, scan := 0, d.scanned
	for {
		offset := bytes.IndexByte(d.buffer[scan:], '\n')
		if offset < 0 {
			break
		}
		end := scan + offset
		if !utf8.Valid(d.buffer[consumed:end]) {
			return nil, ProviderError("invalid UTF-8 stream")
		}
		line := strings.TrimRight(string(d.buffer[consumed:end]), "\r\n")
		if line == "" {
			if len(d.data) > 0 {
				events = append(events, strings.Join(d.data, "\n"))
				d.data, d.dataBytes = nil, 0
			}
		} else if data, ok := strings.CutPrefix(line, "data:"); ok {
			if d.dataBytes += len(data) + 1; d.dataBytes > maxEventBytes {
				return nil, errEventSize
			}
			d.data = append(d.data, strings.TrimPrefix(data, " "))
		}
		consumed = end + 1
		scan = consumed
	}
	d.buffer = d.buffer[:copy(d.buffer, d.buffer[consumed:])]
	d.scanned = len(d.buffer)
	if len(d.buffer)+d.dataBytes > maxEventBytes {
		return nil, errEventSize
	}
	return events, nil
}

type partialTool struct {
	id, name, arguments string
	diagnostic          ToolArgumentDiagnostic
	// named is set after the name of the call was reported.
	named bool
}

type update struct {
	text, reasoning string
	tools           []ToolCall
}

type accumulator struct {
	reply           Reply
	text, reasoning protocol.GrowingText
	tools           map[uint64]*partialTool
	// Responses can complete a function call before the terminal response.
	// These partials stay separate, so the reply comes from the terminal output.
	responseTools map[uint64]*partialTool
	emitted       map[[3]string]bool
	finished      bool
	// token is masked if an error event repeats it.
	token Secret
}

func newAccumulator() *accumulator {
	return &accumulator{tools: map[uint64]*partialTool{}, responseTools: map[uint64]*partialTool{},
		emitted: map[[3]string]bool{}}
}

func tool(tools map[uint64]*partialTool, index uint64) *partialTool {
	if tools[index] == nil {
		tools[index] = &partialTool{}
	}
	return tools[index]
}

func (a *accumulator) accept(kind Kind, v value, request Request) (update, error) {
	var u update
	if v.has("error") || v.get("type").text() == "error" {
		return u, payloadRejection(v, a.token)
	}
	switch kind {
	case Anthropic, Claude:
		return u, a.acceptAnthropic(v, request, &u)
	case Codex:
		return u, a.acceptResponses(v, request, &u)
	}
	return u, a.acceptChat(v, request, &u)
}

func first(v value) value {
	if list := v.items(); len(list) > 0 {
		return list[0]
	}
	return value{}
}

func (a *accumulator) acceptChat(v value, request Request, u *update) error {
	choice := first(v.get("choices"))
	delta := choice.get("delta")
	u.text += delta.get("content").text()
	for _, name := range []string{"reasoning_content", "reasoning", "thinking"} {
		if text, ok := delta.get(name).str(); ok {
			u.reasoning += text
			break
		}
	}
	for _, call := range delta.get("tool_calls").items() {
		index, indexed := call.get("index").uint()
		t := tool(a.tools, index)
		t.diagnostic.ChatFragments++
		if !indexed {
			t.diagnostic.UnindexedFragments++
		}
		if id, ok := call.get("id").str(); ok {
			t.diagnostic.IDFields++
			t.id += id
		}
		if name, ok := call.get("function", "name").str(); ok {
			t.diagnostic.NameFields++
			t.name += name
		}
		if arguments, ok := call.get("function", "arguments").str(); ok {
			t.diagnostic.ArgumentFragments++
			t.arguments += arguments
		}
	}
	if reason, ok := choice.get("finish_reason").str(); ok {
		a.finished = true
		a.reply.Truncated = reason == "length" || reason == "max_tokens"
		a.reply.StopReason = reason
		if err := a.finishTools(request, u); err != nil {
			return err
		}
	}
	if v.has("usage") {
		// OpenAI counts cached tokens inside the prompt. Store only the
		// uncached part, so one rule holds for all providers.
		usage := v.get("usage")
		cached, ok := usage.get("prompt_tokens_details", "cached_tokens").uint()
		if !ok {
			cached = usage.get("prompt_cache_hit_tokens").number()
		}
		a.reply.Usage.InputTokens = subtract(usage.get("prompt_tokens").number(), cached)
		a.reply.Usage.OutputTokens = usage.get("completion_tokens").number()
		a.reply.Usage.CacheReadTokens = cached
	}
	return nil
}

func subtract(a, b uint64) uint64 { return a - min(a, b) }

// finishTools emits every streamed tool call at the end of a message.
func (a *accumulator) finishTools(request Request, u *update) error {
	for _, index := range slices.Sorted(maps.Keys(a.tools)) {
		if err := a.readyTool(a.tools, index, request, true, u); err != nil {
			if a.reply.Truncated {
				return ProviderError(truncatedToolCall)
			}
			return err
		}
	}
	return nil
}

func (a *accumulator) acceptAnthropic(v value, request Request, u *update) error {
	index := v.get("index").number()
	switch v.get("type").text() {
	case "message_start":
		usage := v.get("message", "usage")
		a.reply.Usage.InputTokens = usage.get("input_tokens").number()
		a.reply.Usage.CacheReadTokens = usage.get("cache_read_input_tokens").number()
		a.reply.Usage.CacheWriteTokens = usage.get("cache_creation_input_tokens").number()
	case "content_block_start":
		block := v.get("content_block")
		if block.get("type").text() == "tool_use" {
			initial := ""
			if input, ok := block.get("input").object(); ok && len(input) > 0 {
				initial = string(block.get("input").encode())
			}
			a.tools[index] = &partialTool{id: block.get("id").text(), name: block.get("name").text(), arguments: initial}
		}
		u.text += block.get("text").text()
	case "content_block_delta":
		delta := v.get("delta")
		u.text += delta.get("text").text()
		if delta.get("type").text() == "thinking_delta" {
			u.reasoning += delta.get("thinking").text()
		}
		if arguments, ok := delta.get("partial_json").str(); ok {
			tool(a.tools, index).arguments += arguments
		}
	case "content_block_stop":
		return a.readyTool(a.tools, index, request, true, u)
	case "message_delta":
		a.reply.Usage.OutputTokens = v.get("usage", "output_tokens").number()
		reason := v.get("delta", "stop_reason").text()
		a.reply.Truncated = reason == "max_tokens"
		a.reply.StopReason = reason
	case "message_stop":
		a.finished = true
		return a.finishTools(request, u)
	}
	return nil
}

func (a *accumulator) acceptResponses(v value, request Request, u *update) error {
	index := v.get("output_index").number()
	switch v.get("type").text() {
	case "response.output_text.delta":
		u.text += v.get("delta").text()
	case "response.reasoning_summary_text.delta", "response.reasoning_text.delta":
		u.reasoning += v.get("delta").text()
	case "response.output_item.added":
		a.mergeFunctionItem(index, v.get("item"), false)
	case "response.function_call_arguments.delta":
		tool(a.responseTools, index).arguments += v.get("delta").text()
	case "response.function_call_arguments.done":
		t := tool(a.responseTools, index)
		if arguments, ok := v.get("arguments").str(); ok {
			t.arguments = arguments
		}
		return a.readyTool(a.responseTools, index, request, false, u)
	case "response.output_item.done":
		if a.mergeFunctionItem(index, v.get("item"), true) {
			return a.readyTool(a.responseTools, index, request, false, u)
		}
	case "response.completed", "response.done", "response.incomplete":
		return a.responsesTerminal(v, request, u)
	case "response.failed":
		return responsesFailure(v.get("response"), a.token)
	}
	return nil
}

// mergeFunctionItem merges a streamed function_call item. A final item without
// arguments keeps the earlier ones.
func (a *accumulator) mergeFunctionItem(index uint64, item value, done bool) bool {
	if item.get("type").text() != "function_call" {
		return false
	}
	t := tool(a.responseTools, index)
	for _, name := range []string{"call_id", "id"} {
		if id := item.get(name).text(); id != "" {
			t.id = id
			break
		}
	}
	if name := item.get("name").text(); name != "" {
		t.name = name
	}
	if arguments, ok := item.get("arguments").str(); ok && (!done || arguments != "" || t.arguments == "") {
		t.arguments = arguments
	}
	return true
}

// responsesFailure shows why the provider ended a response.
func responsesFailure(response value, token Secret) error {
	cause := response.get("error")
	if cause.isNull() {
		cause = response.get("incomplete_details")
	}
	if cause.isNull() {
		cause = response
	}
	if cause.isNull() {
		return ProviderError("Responses request failed or is incomplete")
	}
	return ProviderError("Responses request failed or is incomplete" + errorDetail(cause.encode(), token))
}

func (a *accumulator) responsesTerminal(v value, request Request, u *update) error {
	event := v.get("type").text()
	response := v.get("response")
	status, ok := response.get("status").str()
	if !ok {
		status = "completed"
		if event == "response.incomplete" {
			status = "incomplete"
		}
	}
	incomplete := status == "incomplete" || event == "response.incomplete"
	reason, hasReason := response.get("incomplete_details", "reason").str()
	if !incomplete && status != "completed" {
		return ProviderError("Responses terminal response is not complete" + errorDetail(response.encode(), a.token))
	}
	// Only an output token stop can continue. A content filter is an error.
	if incomplete && hasReason && reason != "max_output_tokens" {
		return responsesFailure(response, a.token)
	}
	a.finished = true
	a.reply.Truncated = incomplete
	switch {
	case !incomplete:
		a.reply.StopReason = "stop"
	case hasReason:
		a.reply.StopReason = reason
	default:
		a.reply.StopReason = "incomplete"
	}
	cached := response.get("usage", "input_tokens_details", "cached_tokens").number()
	a.reply.Usage.InputTokens = subtract(response.get("usage", "input_tokens").number(), cached)
	a.reply.Usage.OutputTokens = response.get("usage", "output_tokens").number()
	a.reply.Usage.CacheReadTokens = cached
	a.reply.ProviderData = nil
	if response.has("output") {
		a.reply.ProviderData = response.get("output").encode()
	}
	if items, ok := response.get("output").array(); ok {
		return a.responsesOutput(items, request, u)
	}
	return nil
}

func (a *accumulator) responsesOutput(items []value, request Request, u *update) error {
	var text strings.Builder
	found := false
	var completed []uint64
	for i, item := range items {
		switch item.get("type").text() {
		case "message":
			for _, block := range item.get("content").items() {
				if part, ok := block.get("text").str(); ok && block.get("type").text() == "output_text" {
					text.WriteString(part)
					found = true
				}
			}
		case "function_call":
			a.tools[uint64(i)] = &partialTool{id: item.get("call_id").text(), name: item.get("name").text(),
				arguments: item.get("arguments").text()}
			completed = append(completed, uint64(i))
		}
	}
	if found {
		a.reply.Text = text.String()
	}
	for _, index := range completed {
		if err := a.readyTool(a.tools, index, request, false, u); err != nil {
			return err
		}
	}
	return nil
}

// readyTool adds a ready call at most once. Without strict, bad early data is
// ignored until the terminal response supplies the arguments or fails.
func (a *accumulator) readyTool(tools map[uint64]*partialTool, index uint64, request Request, strict bool, u *update) error {
	partial := tools[index]
	if partial == nil || partial.id == "" || partial.name == "" {
		return nil
	}
	call, err := toolCall(partial, request)
	if err != nil {
		if !strict {
			return nil
		}
		return err
	}
	key := [3]string{call.ID, call.Name, string(call.Arguments)}
	if !a.emitted[key] {
		a.emitted[key] = true
		u.tools = append(u.tools, call)
	}
	return nil
}

func toolCall(partial *partialTool, request Request) (ToolCall, error) {
	arguments := jsontext.Value("{}")
	if partial.arguments != "" {
		parsed, err := parseValue([]byte(partial.arguments))
		if err != nil {
			diagnostic := partial.diagnostic
			diagnoseArguments(&diagnostic, partial.arguments)
			return ToolCall{}, &Error{Kind: IncompleteToolCall, Tool: &diagnostic}
		}
		arguments = parsed.encode()
	}
	name := partial.name
	for _, definition := range request.Tools {
		if asciiLower(definition.Name) == asciiLower(name) {
			name = definition.Name
			break
		}
	}
	return ToolCall{ID: partial.id, Name: name, Arguments: arguments}, nil
}

func asciiLower(text string) string {
	return strings.Map(func(r rune) rune {
		if r >= 'A' && r <= 'Z' {
			return r + 'a' - 'A'
		}
		return r
	}, text)
}

// diagnoseArguments locates the failure without keeping argument text. It also
// counts complete leading values, which separates joined calls from a cut one.
func diagnoseArguments(d *ToolArgumentDiagnostic, text string) {
	d.ArgumentBytes = uint(len(text))
	values := jsontext.NewDecoder(strings.NewReader(text), jsontext.AllowDuplicateNames(true))
	var err error
	for {
		if _, err = values.ReadValue(); err != nil {
			break
		}
		d.CompleteJSONValues++
	}
	// The error of the first value gives the position.
	single := jsontext.NewDecoder(strings.NewReader(text))
	_, err = single.ReadValue()
	offset := len(text)
	var syntax *jsontext.SyntacticError
	switch {
	case err == nil:
		// The text continues after a complete value.
		d.JSONSyntax = true
		offset = int(single.InputOffset())
		offset += len(text[offset:]) - len(strings.TrimLeft(text[offset:], " \t\r\n")) + 1
	case errors.Is(err, io.ErrUnexpectedEOF), err == io.EOF:
		d.JSONEOF = true
	default:
		d.JSONSyntax = true
		if errors.As(err, &syntax) {
			offset = int(syntax.ByteOffset) + 1
		}
	}
	offset = min(offset, len(text))
	d.JSONLine = uint(strings.Count(text[:offset], "\n") + 1)
	d.JSONColumn = uint(offset - strings.LastIndexByte(text[:offset], '\n') - 1)
}

// handleData applies one data payload and forwards its events.
func (p *HTTPProvider) handleData(x *exchange, data string, request Request, a *accumulator, events chan<- Event) error {
	if data == "[DONE]" {
		// Some gateways omit finish_reason, so the sentinel also ends a stream.
		a.finished = true
		return nil
	}
	v, err := parseValue([]byte(data))
	if err != nil {
		return ProviderError("malformed SSE JSON")
	}
	kind := p.kind
	if p.responses {
		kind = Codex
	}
	u, err := a.accept(kind, v, request)
	if err != nil {
		return err
	}
	if u.reasoning != "" && len(a.reply.Reasoning) < maxReasoningBytes {
		text := truncateUTF8(u.reasoning, maxReasoningBytes-len(a.reply.Reasoning))
		a.reply.Reasoning = a.reasoning.Append(a.reply.Reasoning, text)
		if err := Send(x.parent, events, ReasoningDeltaEvent{text}); err != nil {
			return err
		}
	}
	if u.text != "" {
		a.reply.Text = a.text.Append(a.reply.Text, u.text)
		if err := Send(x.parent, events, TextDeltaEvent{u.text}); err != nil {
			return err
		}
	}
	for _, tools := range []map[uint64]*partialTool{a.tools, a.responseTools} {
		for _, partial := range tools {
			if partial.named || partial.name == "" {
				continue
			}
			partial.named = true
			if err := Send(x.parent, events, ToolCallNamedEvent{partial.name}); err != nil {
				return err
			}
		}
	}
	for _, call := range u.tools {
		if err := Send(x.parent, events, ToolCallReadyEvent{call}); err != nil {
			return err
		}
	}
	return nil
}

var errNoTerminal = ProviderError("stream ended without a terminal event")

func noStream(head []byte, token Secret) error {
	return ProviderError(errNoTerminal.Message + errorDetail(head, token))
}

func (p *HTTPProvider) readEvents(x *exchange, body io.Reader, request Request, events chan<- Event) (Reply, error) {
	var d decoder
	a := newAccumulator()
	a.token = p.token
	// A body without any event is an error reply, so it is shown.
	var head []byte
	streamed := false
	err := x.chunks(body, events, func(chunk []byte) error {
		head = append(head, chunk[:min(len(chunk), rejectionBytes-len(head))]...)
		list, err := d.push(chunk)
		if err != nil {
			return err
		}
		streamed = streamed || len(list) > 0
		for _, data := range list {
			if err := p.handleData(x, data, request, a, events); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return Reply{}, err
	}
	if !a.finished {
		if !streamed {
			return Reply{}, noStream(head, p.token)
		}
		return Reply{}, errNoTerminal
	}
	for _, index := range slices.Sorted(maps.Keys(a.tools)) {
		call, err := toolCall(a.tools[index], request)
		if err != nil {
			return Reply{}, err
		}
		a.reply.ToolCalls = append(a.reply.ToolCalls, call)
	}
	if p.kind == OpenAI && p.responses && a.reply.ProviderData != nil {
		name, _ := p.kind.MarshalText()
		a.reply.ProviderData = mustEncode(object{"provider": string(name), "model": p.model.ID, "items": a.reply.ProviderData})
	}
	return a.reply, nil
}

// commandCode is the reply that the Command Code event lines build up.
type commandCode struct {
	reply                              Reply
	text, reasoning                    protocol.GrowingText
	finished, malformedTool, sawOutput bool
	// token is masked if an error event repeats it.
	token Secret
}

func (p *HTTPProvider) readCommandCode(x *exchange, body io.Reader, events chan<- Event) (Reply, error) {
	state := &commandCode{token: p.token}
	var buffer, head []byte
	scanned := 0
	err := x.chunks(body, events, func(chunk []byte) error {
		head = append(head, chunk[:min(len(chunk), rejectionBytes-len(head))]...)
		buffer = append(buffer, chunk...)
		consumed := 0
		for {
			offset := bytes.IndexByte(buffer[scanned:], '\n')
			if offset < 0 {
				break
			}
			end := scanned + offset + 1
			if err := state.line(x, buffer[consumed:end], events); err != nil {
				return err
			}
			consumed, scanned = end, end
		}
		buffer = buffer[:copy(buffer, buffer[consumed:])]
		scanned = len(buffer)
		return nil
	})
	if err == nil && len(buffer) > 0 {
		err = state.line(x, buffer, events)
	}
	if err != nil {
		return Reply{}, err
	}
	if !state.finished {
		if !state.sawOutput {
			return Reply{}, noStream(head, p.token)
		}
		return Reply{}, errNoTerminal
	}
	if state.malformedTool {
		if state.reply.Truncated {
			return Reply{}, ProviderError(truncatedToolCall)
		}
		return Reply{}, &Error{Kind: IncompleteToolCall}
	}
	return state.reply, nil
}

func (c *commandCode) line(x *exchange, raw []byte, events chan<- Event) error {
	if !utf8.Valid(raw) {
		return ProviderError("invalid UTF-8 stream")
	}
	line := bytes.TrimSpace(raw)
	if len(line) == 0 {
		return nil
	}
	if len(line) > maxEventBytes {
		return ProviderError("stream event exceeds 1 MiB")
	}
	v, err := parseValue(line)
	if err != nil {
		return nil
	}
	switch v.get("type").text() {
	case "text-delta":
		if text := v.get("text").text(); text != "" {
			c.sawOutput = true
			c.reply.Text = c.text.Append(c.reply.Text, text)
			return Send(x.parent, events, TextDeltaEvent{text})
		}
	case "reasoning-delta":
		if text := v.get("text").text(); text != "" {
			c.sawOutput = true
			if len(c.reply.Reasoning) < maxReasoningBytes {
				text = truncateUTF8(text, maxReasoningBytes-len(c.reply.Reasoning))
				c.reply.Reasoning = c.reasoning.Append(c.reply.Reasoning, text)
				return Send(x.parent, events, ReasoningDeltaEvent{text})
			}
		}
	case "tool-call":
		return c.toolCall(x, v, events)
	case "finish":
		c.finish(v)
	case "error":
		return commandCodeError(v, c.sawOutput, c.token)
	case "abort":
		return ErrCancelled
	}
	return nil
}

func (c *commandCode) toolCall(x *exchange, v value, events chan<- Event) error {
	id, name := v.get("toolCallId").text(), v.get("toolName").text()
	if id == "" || name == "" {
		return nil
	}
	c.sawOutput = true
	arguments := v.get("input")
	if !v.has("input") {
		arguments = v.get("args")
	}
	text, isText := arguments.str()
	switch {
	case arguments.isNull(), isText && strings.TrimSpace(text) == "":
		arguments = value{map[string]any{}}
	case isText:
		parsed, err := parseValue([]byte(text))
		if err != nil {
			// Read the terminal reason before classifying a cut call.
			c.malformedTool = true
			return nil
		}
		arguments = parsed
	}
	call := ToolCall{ID: id, Name: name, Arguments: arguments.encode()}
	if err := Send(x.parent, events, ToolCallReadyEvent{call}); err != nil {
		return err
	}
	c.reply.ToolCalls = append(c.reply.ToolCalls, call)
	return nil
}

func (c *commandCode) finish(v value) {
	c.finished = true
	usage := v.get("totalUsage")
	read := usage.get("inputTokenDetails", "cacheReadTokens").number()
	write := usage.get("inputTokenDetails", "cacheWriteTokens").number()
	c.reply.Usage = Usage{
		InputTokens:      subtract(subtract(usage.get("inputTokens").number(), read), write),
		OutputTokens:     usage.get("outputTokens").number(),
		CacheReadTokens:  read,
		CacheWriteTokens: write,
	}
	reason, ok := v.get("rawFinishReason").str()
	if !ok {
		if reason, ok = v.get("finishReason").str(); !ok {
			reason = "end_turn"
		}
	}
	reason = asciiLower(reason)
	c.reply.Truncated = reason == "length" || reason == "max_tokens"
	switch reason {
	case "tool-calls", "tool_calls", "tool_use":
		c.reply.StopReason = "tool_calls"
	case "length", "max_tokens":
		c.reply.StopReason = "max_tokens"
	case "refusal":
		c.reply.StopReason = "refusal"
	default:
		c.reply.StopReason = "stop"
	}
}

func shortStatus(v value) (int, bool) {
	n, ok := v.uint()
	if !ok || n > math.MaxUint16 {
		return 0, false
	}
	return int(n), true
}

func commandCodeError(v value, sawOutput bool, token Secret) error {
	e := v.get("error")
	var status int
	var hasStatus bool
	message, isText := e.str()
	if isText {
		parsed, _ := parseValue([]byte(message))
		n := parsed.get("status")
		if _, ok := n.uint(); !ok {
			n = parsed.get("error", "status")
		}
		status, hasStatus = shortStatus(n)
	} else {
		n := e.get("statusCode")
		if _, ok := n.uint(); !ok {
			n = e.get("status")
		}
		status, hasStatus = shortStatus(n)
		message = e.get("message").text()
	}
	lower := asciiLower(message)
	contains := func(markers ...string) bool {
		return slices.ContainsFunc(markers, func(m string) bool { return strings.Contains(lower, m) })
	}
	shown := e.encode()
	if isText {
		shown = []byte(message)
	}
	text := "Command Code emitted an error event" + errorDetail(shown, token)
	if hasStatus && status == 413 || contains("context") && contains("limit", "too large", "exceeded") {
		return &Error{Kind: ContextLimit, Message: text}
	}
	quota := hasStatus && (status == 402 || status == 429) || contains("premium_credits_exhausted",
		"model_not_in_plan", "insufficient credits", "insufficient_quota", "quota_exceeded",
		"usage_limit_reached", "billing_hard_limit")
	if quota && !sawOutput {
		return &Error{Kind: Quota, Message: text}
	}
	if hasStatus {
		return &Error{Kind: ProviderRejected, Status: status, Message: text}
	}
	return ProviderError(text)
}

// parseSeconds reads a retry-after number.
func parseSeconds(text string) (uint64, bool) {
	n, err := strconv.ParseUint(strings.TrimPrefix(text, "+"), 10, 64)
	return n, err == nil
}
