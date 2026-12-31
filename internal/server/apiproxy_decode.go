package server

// Strict mappings for the supported text and client-tool subset.

import (
	"encoding/json/jsontext"
	"errors"
	"slices"
	"sort"
	"strings"

	"github.com/VBenevides/spore/internal/models"
)

type proxyProtocol uint8

const (
	protoChat proxyProtocol = iota
	protoResponses
	protoMessages
)

func (p proxyProtocol) wire() models.Wire {
	switch p {
	case protoResponses:
		return models.ResponsesWire
	case protoMessages:
		return models.MessagesWire
	}
	return models.ChatWire
}

type decodedProxyRequest struct {
	request        models.Request
	stream         bool
	includeUsage   bool
	responseFormat jsontext.Value
	hasFormat      bool
}

func decodeFailure(message string) error { return errors.New(message) }

func checkFields(value jsontext.Value, allowed []string) error {
	object, ok := parseJSONObject(value)
	if !ok {
		return decodeFailure("Expected a JSON object")
	}
	keys := make([]string, 0, len(object))
	for key := range object {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	for _, key := range keys {
		if slices.Contains(allowed, key) {
			continue
		}
		var field strings.Builder
		for _, character := range key {
			if character >= 'a' && character <= 'z' || character >= 'A' && character <= 'Z' ||
				character >= '0' && character <= '9' || character == '_' || character == '-' || character == '.' {
				if field.Len() < 64 {
					field.WriteRune(character)
				}
			}
		}
		if field.Len() == 0 {
			return decodeFailure("Unsupported request field")
		}
		return decodeFailure("Unsupported request field: " + field.String())
	}
	return nil
}

func jsonText(value jsontext.Value) (string, error) {
	text, ok := jsonStringValue(value)
	if !ok {
		return "", decodeFailure("Expected text")
	}
	return text, nil
}

func requiredText(object jsonObject, key string) (string, error) {
	text, err := jsonText(fieldValue(object, key))
	if err != nil {
		return "", err
	}
	if text == "" {
		return "", decodeFailure("Required text is empty")
	}
	return text, nil
}

func messageContent(value jsontext.Value) (string, error) {
	if len(value) == 0 || value.Kind() == 'n' {
		return "", nil
	}
	if text, ok := jsonStringValue(value); ok {
		return text, nil
	}
	parts, ok := parseJSONArray(value)
	if !ok {
		return "", decodeFailure("Unsupported message content")
	}
	var output strings.Builder
	for _, part := range parts {
		if err := checkFields(part, []string{"type", "text", "annotations"}); err != nil {
			return "", err
		}
		object, _ := parseJSONObject(part)
		kind, _ := fieldString(object, "type")
		if kind != "text" && kind != "input_text" && kind != "output_text" {
			return "", decodeFailure("Only text content is supported")
		}
		if raw, present := object["annotations"]; present {
			annotations, arrayOK := parseJSONArray(raw)
			if !arrayOK || len(annotations) != 0 {
				return "", decodeFailure("Annotations are not supported")
			}
		}
		text, err := jsonText(fieldValue(object, "text"))
		if err != nil {
			return "", err
		}
		output.WriteString(text)
	}
	return output.String(), nil
}

func proxyMessage(role, text string) models.Message {
	return models.Message{Role: role, Text: text}
}

func decodeToolCall(value jsontext.Value, anthropic bool) (models.ToolCall, error) {
	var none models.ToolCall
	if anthropic {
		if err := checkFields(value, []string{"type", "id", "name", "input"}); err != nil {
			return none, err
		}
		object, _ := parseJSONObject(value)
		input := fieldValue(object, "input")
		if input.Kind() != '{' {
			return none, decodeFailure("Tool input must be an object")
		}
		id, err := requiredText(object, "id")
		if err != nil {
			return none, err
		}
		name, err := requiredText(object, "name")
		if err != nil {
			return none, err
		}
		return models.ToolCall{ID: id, Name: name, Arguments: input.Clone()}, nil
	}
	if err := checkFields(value, []string{"type", "id", "function"}); err != nil {
		return none, err
	}
	object, _ := parseJSONObject(value)
	kind, _ := fieldString(object, "type")
	if kind != "function" {
		return none, decodeFailure("Only function tools are supported")
	}
	functionRaw := fieldValue(object, "function")
	if err := checkFields(functionRaw, []string{"name", "arguments"}); err != nil {
		return none, err
	}
	function, _ := parseJSONObject(functionRaw)
	argumentsText, err := jsonText(fieldValue(function, "arguments"))
	if err != nil {
		return none, err
	}
	arguments := jsontext.Value(argumentsText)
	if !arguments.IsValid() {
		return none, decodeFailure("Tool arguments must be JSON")
	}
	parsedArguments, objectOK := parseJSONObject(arguments)
	if !objectOK {
		return none, decodeFailure("Tool arguments must be an object")
	}
	_ = parsedArguments
	id, err := requiredText(object, "id")
	if err != nil {
		return none, err
	}
	name, err := requiredText(function, "name")
	if err != nil {
		return none, err
	}
	return models.ToolCall{ID: id, Name: name, Arguments: arguments.Clone()}, nil
}

func decodeChatMessage(value jsontext.Value, system *strings.Builder, messages *[]models.Message) error {
	if err := checkFields(value, []string{"role", "content", "tool_calls", "tool_call_id"}); err != nil {
		return err
	}
	object, _ := parseJSONObject(value)
	role, err := requiredText(object, "role")
	if err != nil {
		return err
	}
	if role == "system" || role == "developer" {
		if _, present := object["tool_calls"]; present {
			return decodeFailure("System messages cannot contain tool fields")
		}
		if _, present := object["tool_call_id"]; present {
			return decodeFailure("System messages cannot contain tool fields")
		}
		if system.Len() > 0 {
			system.WriteByte('\n')
		}
		content, err := messageContent(fieldValue(object, "content"))
		if err != nil {
			return err
		}
		system.WriteString(content)
		return nil
	}
	if role != "user" && role != "assistant" && role != "tool" {
		return decodeFailure("Unsupported message role")
	}
	content, err := messageContent(fieldValue(object, "content"))
	if err != nil {
		return err
	}
	output := proxyMessage(role, content)
	if callsRaw, present := object["tool_calls"]; present {
		if role != "assistant" {
			return decodeFailure("Only assistant messages can call tools")
		}
		calls, arrayOK := parseJSONArray(callsRaw)
		if !arrayOK {
			return decodeFailure("Expected tool calls")
		}
		for _, callRaw := range calls {
			call, err := decodeToolCall(callRaw, false)
			if err != nil {
				return err
			}
			output.ToolCalls = append(output.ToolCalls, call)
		}
	}
	if role == "tool" {
		id, err := requiredText(object, "tool_call_id")
		if err != nil {
			return err
		}
		output.ToolCallID = &id
	} else if _, present := object["tool_call_id"]; present {
		return decodeFailure("Only tool messages can contain tool_call_id")
	}
	*messages = append(*messages, output)
	return nil
}

func decodeAnthropicMessage(value jsontext.Value, messages *[]models.Message) error {
	if err := checkFields(value, []string{"role", "content"}); err != nil {
		return err
	}
	object, _ := parseJSONObject(value)
	role, err := requiredText(object, "role")
	if err != nil {
		return err
	}
	if role != "user" && role != "assistant" {
		return decodeFailure("Unsupported message role")
	}
	rawContent := fieldValue(object, "content")
	if text, ok := jsonStringValue(rawContent); ok {
		*messages = append(*messages, proxyMessage(role, text))
		return nil
	}
	blocks, ok := parseJSONArray(rawContent)
	if !ok {
		return decodeFailure("Expected message content")
	}
	output := proxyMessage(role, "")
	for _, block := range blocks {
		blockObject, _ := parseJSONObject(block)
		kind, _ := fieldString(blockObject, "type")
		switch {
		case kind == "text":
			if err := checkFields(block, []string{"type", "text"}); err != nil {
				return err
			}
			text, err := jsonText(fieldValue(blockObject, "text"))
			if err != nil {
				return err
			}
			output.Text += text
		case kind == "tool_use" && role == "assistant":
			call, err := decodeToolCall(block, true)
			if err != nil {
				return err
			}
			output.ToolCalls = append(output.ToolCalls, call)
		case kind == "tool_result" && role == "user":
			if err := checkFields(block, []string{"type", "tool_use_id", "content", "is_error"}); err != nil {
				return err
			}
			if output.Text != "" {
				*messages = append(*messages, output)
				output = proxyMessage(role, "")
			}
			content, err := messageContent(fieldValue(blockObject, "content"))
			if err != nil {
				return err
			}
			result := proxyMessage("tool", content)
			id, err := requiredText(blockObject, "tool_use_id")
			if err != nil {
				return err
			}
			result.ToolCallID = &id
			if rawError, present := blockObject["is_error"]; present {
				value, ok := jsonBoolValue(rawError)
				if !ok {
					return decodeFailure("is_error must be boolean")
				}
				result.IsError = value
			}
			*messages = append(*messages, result)
		default:
			return decodeFailure("Unsupported message block")
		}
	}
	if output.Text != "" || len(output.ToolCalls) > 0 {
		*messages = append(*messages, output)
	}
	return nil
}

func decodeResponseItem(value jsontext.Value, system *strings.Builder, messages *[]models.Message) error {
	object, _ := parseJSONObject(value)
	kind, kindOK := fieldString(object, "type")
	if !kindOK || kind == "message" {
		if err := checkFields(value, []string{"type", "role", "content", "id", "status"}); err != nil {
			return err
		}
		copyObject, _ := parseJSONObject(value)
		delete(copyObject, "type")
		delete(copyObject, "id")
		delete(copyObject, "status")
		copyValue := mustJSONText(copyObject)
		return decodeChatMessage(copyValue, system, messages)
	}
	switch kind {
	case "function_call":
		if err := checkFields(value, []string{"type", "id", "status", "call_id", "name", "arguments"}); err != nil {
			return err
		}
		argumentsText, err := jsonText(fieldValue(object, "arguments"))
		if err != nil {
			return err
		}
		arguments := jsontext.Value(argumentsText)
		if !arguments.IsValid() {
			return decodeFailure("Tool arguments must be JSON")
		}
		if _, ok := parseJSONObject(arguments); !ok {
			return decodeFailure("Tool arguments must be an object")
		}
		id, err := requiredText(object, "call_id")
		if err != nil {
			return err
		}
		name, err := requiredText(object, "name")
		if err != nil {
			return err
		}
		output := proxyMessage("assistant", "")
		output.ToolCalls = append(output.ToolCalls, models.ToolCall{
			ID: id, Name: name, Arguments: arguments.Clone(),
		})
		*messages = append(*messages, output)
		return nil
	case "function_call_output":
		if err := checkFields(value, []string{"type", "id", "call_id", "output"}); err != nil {
			return err
		}
		text, err := jsonText(fieldValue(object, "output"))
		if err != nil {
			return err
		}
		output := proxyMessage("tool", text)
		id, err := requiredText(object, "call_id")
		if err != nil {
			return err
		}
		output.ToolCallID = &id
		*messages = append(*messages, output)
		return nil
	}
	return decodeFailure("Unsupported response input item")
}

func countTokensEstimate(value jsontext.Value) (int, error) {
	object, ok := parseJSONObject(value)
	if ok {
		if _, present := object["max_tokens"]; !present {
			object["max_tokens"] = jsontext.Value("1")
			value = mustJSONText(object)
		}
	}
	decoded, err := decodeProxy(protoMessages, value)
	if err != nil {
		return 0, err
	}
	return int(decoded.request.EstimatedTokens()), nil
}

var chatAllowedKeys = []string{
	"model", "messages", "stream", "stream_options", "max_tokens",
	"max_completion_tokens", "tools", "tool_choice", "response_format",
	"temperature", "top_p", "presence_penalty", "frequency_penalty", "seed",
	"stop", "user", "parallel_tool_calls", "service_tier", "reasoning_effort",
	"prompt_cache_key", "prompt_cache_retention", "prompt_cache_options", "metadata",
}

var responsesAllowedKeys = []string{
	"model", "input", "instructions", "stream", "max_output_tokens", "tools",
	"tool_choice", "store", "temperature", "top_p", "parallel_tool_calls",
	"service_tier", "metadata", "prompt_cache_key",
}

var messagesAllowedKeys = []string{
	"model", "messages", "system", "stream", "max_tokens", "tools", "tool_choice",
	"temperature", "top_p", "top_k", "stop_sequences", "metadata", "service_tier",
}

func proxyAllowedKeys(protocol proxyProtocol) []string {
	switch protocol {
	case protoResponses:
		return responsesAllowedKeys
	case protoMessages:
		return messagesAllowedKeys
	}
	return chatAllowedKeys
}

func checkToolChoice(protocol proxyProtocol, object jsonObject) error {
	choice, present := object["tool_choice"]
	if !present {
		return nil
	}
	auto := false
	if protocol == protoMessages {
		if err := checkFields(choice, []string{"type"}); err != nil {
			return err
		}
		choiceObject, _ := parseJSONObject(choice)
		kind, _ := fieldString(choiceObject, "type")
		auto = kind == "auto"
	} else {
		kind, _ := jsonStringValue(choice)
		auto = kind == "auto"
	}
	if auto {
		return nil
	}
	return decodeFailure("Only automatic tool choice is supported")
}

func decodeStreamUsage(object jsonObject, stream bool) (bool, error) {
	optionsRaw, present := object["stream_options"]
	if !present {
		return false, nil
	}
	if err := checkFields(optionsRaw, []string{"include_usage"}); err != nil {
		return false, err
	}
	options, _ := parseJSONObject(optionsRaw)
	raw, present := options["include_usage"]
	includeUsage, ok := jsonBoolValue(raw)
	if !present || !ok {
		return false, decodeFailure("include_usage must be boolean")
	}
	if !stream {
		return false, decodeFailure("stream_options requires streaming")
	}
	return includeUsage, nil
}

func decodeOutputLimit(protocol proxyProtocol, object jsonObject) (uint64, error) {
	var limits []jsontext.Value
	for _, key := range []string{"max_tokens", "max_completion_tokens", "max_output_tokens"} {
		if value, present := object[key]; present {
			limits = append(limits, value)
		}
	}
	if len(limits) > 1 {
		return 0, decodeFailure("Use one output token limit")
	}
	if protocol == protoMessages && len(limits) == 0 {
		return 0, decodeFailure("max_tokens is required")
	}
	if len(limits) == 0 {
		return 4096, nil
	}
	value, ok := jsonUintValue(limits[0])
	if !ok || value < 1 || value > 65536 {
		return 0, decodeFailure("Output token limit must be between 1 and 65536")
	}
	return value, nil
}

func decodeProxyMessages(protocol proxyProtocol, object jsonObject, system *strings.Builder) ([]models.Message, error) {
	var messages []models.Message
	switch protocol {
	case protoResponses:
		input := fieldValue(object, "input")
		if text, ok := jsonStringValue(input); ok {
			messages = append(messages, proxyMessage("user", text))
		} else {
			items, ok := parseJSONArray(input)
			if !ok {
				return nil, decodeFailure("input must be text or an array")
			}
			for _, item := range items {
				if err := decodeResponseItem(item, system, &messages); err != nil {
					return nil, err
				}
			}
		}
	default:
		rawMessages, ok := arrayField(object, "messages")
		if !ok {
			return nil, decodeFailure("messages must be an array")
		}
		for _, item := range rawMessages {
			var err error
			if protocol == protoChat {
				err = decodeChatMessage(item, system, &messages)
			} else {
				err = decodeAnthropicMessage(item, &messages)
			}
			if err != nil {
				return nil, err
			}
		}
	}
	if len(messages) == 0 {
		return nil, decodeFailure("At least one message is required")
	}
	return messages, nil
}

func decodeToolDefinition(protocol proxyProtocol, tool jsontext.Value) (jsonObject, error) {
	var definition jsonObject
	switch protocol {
	case protoMessages:
		if err := checkFields(tool, []string{"name", "description", "input_schema"}); err != nil {
			return nil, err
		}
		definition, _ = parseJSONObject(tool)
		return definition, nil
	case protoChat:
		if err := checkFields(tool, []string{"type", "function"}); err != nil {
			return nil, err
		}
		object, _ := parseJSONObject(tool)
		kind, _ := fieldString(object, "type")
		if kind != "function" {
			return nil, decodeFailure("Only function tools are supported")
		}
		raw := fieldValue(object, "function")
		if err := checkFields(raw, []string{"name", "description", "parameters", "strict"}); err != nil {
			return nil, err
		}
		definition, _ = parseJSONObject(raw)
	case protoResponses:
		if err := checkFields(tool, []string{"type", "name", "description", "parameters", "strict"}); err != nil {
			return nil, err
		}
		definition, _ = parseJSONObject(tool)
		kind, _ := fieldString(definition, "type")
		if kind != "function" {
			return nil, decodeFailure("Only function tools are supported")
		}
	}
	if raw, present := definition["strict"]; present {
		value, ok := jsonBoolValue(raw)
		if !ok || value {
			return nil, decodeFailure("Strict tools are not supported")
		}
	}
	return definition, nil
}

func decodeProxyTools(protocol proxyProtocol, object jsonObject) ([]models.ToolDefinition, error) {
	tools := []models.ToolDefinition{}
	rawTools, present := object["tools"]
	if !present {
		return tools, nil
	}
	definitions, ok := parseJSONArray(rawTools)
	if !ok {
		return nil, decodeFailure("tools must be an array")
	}
	for _, tool := range definitions {
		definition, err := decodeToolDefinition(protocol, tool)
		if err != nil {
			return nil, err
		}
		parametersKey := "parameters"
		if protocol == protoMessages {
			parametersKey = "input_schema"
		}
		parameters := fieldValue(definition, parametersKey)
		if parameters.Kind() != '{' {
			return nil, decodeFailure("Tool parameters must be an object")
		}
		name, err := requiredText(definition, "name")
		if err != nil {
			return nil, err
		}
		for _, existing := range tools {
			if existing.Name == name {
				return nil, decodeFailure("Tool names must be unique")
			}
		}
		description := ""
		if raw, present := definition["description"]; present {
			description, err = jsonText(raw)
			if err != nil {
				return nil, err
			}
		}
		tools = append(tools, models.ToolDefinition{
			Name: name, Description: description, Parameters: parameters.Clone(),
		})
	}
	return tools, nil
}

func decodeResponseFormat(object jsonObject) (jsontext.Value, bool, error) {
	format, present := object["response_format"]
	if !present {
		return nil, false, nil
	}
	formatObject, ok := parseJSONObject(format)
	if !ok {
		return nil, false, decodeFailure("response_format must be an object")
	}
	kind, _ := fieldString(formatObject, "type")
	switch kind {
	case "json_object":
		return mustJSONText(map[string]any{"type": "json_object"}), true, nil
	case "json_schema":
		rawSchema, present := formatObject["json_schema"]
		schema, ok := parseJSONObject(rawSchema)
		if !present || !ok {
			return nil, false, decodeFailure("response_format requires json_schema")
		}
		rawValue, present := schema["schema"]
		if !present || rawValue.Kind() != '{' {
			return nil, false, decodeFailure("response_format requires a schema object")
		}
		name := jsontext.Value("null")
		if rawName, present := schema["name"]; present {
			name = rawName.Clone()
		}
		bounded := mustJSONText(map[string]jsontext.Value{"name": name, "schema": rawValue.Clone()})
		if len(bounded) > 16_384 {
			return nil, false, decodeFailure("response_format schema exceeds the size limit")
		}
		return bounded, true, nil
	}
	return nil, false, decodeFailure("Unsupported response_format")
}

func decodeProxy(protocol proxyProtocol, value jsontext.Value) (decodedProxyRequest, error) {
	var none decodedProxyRequest
	if err := checkFields(value, proxyAllowedKeys(protocol)); err != nil {
		return none, err
	}
	object, _ := parseJSONObject(value)
	if raw, present := object["model"]; present {
		if _, ok := jsonStringValue(raw); !ok {
			return none, decodeFailure("model must be text")
		}
	}
	stream := false
	if raw, present := object["stream"]; present {
		value, ok := jsonBoolValue(raw)
		if !ok {
			return none, decodeFailure("stream must be boolean")
		}
		stream = value
	}
	if raw, present := object["store"]; present {
		value, ok := jsonBoolValue(raw)
		if !ok || value {
			return none, decodeFailure("Stored responses are not supported")
		}
	}
	if err := checkToolChoice(protocol, object); err != nil {
		return none, err
	}
	format, hasFormat, err := decodeResponseFormat(object)
	if err != nil {
		return none, err
	}
	includeUsage, err := decodeStreamUsage(object, stream)
	if err != nil {
		return none, err
	}
	maxOutputTokens, err := decodeOutputLimit(protocol, object)
	if err != nil {
		return none, err
	}
	var system strings.Builder
	switch protocol {
	case protoMessages:
		content, err := messageContent(fieldValue(object, "system"))
		if err != nil {
			return none, err
		}
		system.WriteString(content)
	case protoResponses:
		if raw, present := object["instructions"]; present {
			text, err := jsonText(raw)
			if err != nil {
				return none, err
			}
			system.WriteString(text)
		}
	}
	messages, err := decodeProxyMessages(protocol, object, &system)
	if err != nil {
		return none, err
	}
	tools, err := decodeProxyTools(protocol, object)
	if err != nil {
		return none, err
	}
	return decodedProxyRequest{
		request: models.Request{
			System: system.String(), Messages: messages, Tools: tools,
			MaxOutputTokens: uint(maxOutputTokens),
		},
		stream: stream, includeUsage: includeUsage,
		responseFormat: format, hasFormat: hasFormat,
	}, nil
}
