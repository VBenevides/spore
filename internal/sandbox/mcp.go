package sandbox

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	mcpRequestLimit        = 32_768
	mcpToolFrameLimit      = 65_536
	mcpToolResponseLimit   = 262_144
	mcpLargeFrameLimit     = 524_288
	mcpLargeResponseLimit  = 786_432
	mcpMessageLimit        = 64
	mcpToolLimit           = 32
	mcpResourceLimit       = 200
	mcpResourceContent     = 32
	mcpPromptLimit         = 200
	mcpPromptArgumentLimit = 64
	mcpPromptMessageLimit  = 16
	mcpResourceTextLimit   = 262_144
	mcpResourceVisible     = 300_000
	mcpPromptMessageBytes  = 32_768
	mcpPromptTextLimit     = 65_536
	mcpPromptVisible       = 80_000
	mcpListVisible         = 262_144
	mcpURILimit            = 2048
	mcpArgumentBytes       = 16_000
	mcpNameLimit           = 256
	mcpDescriptionLimit    = 1024
	mcpVersion             = "0.1.5"
	mcpProtocolVersion     = "2025-03-26"
	mcpDeadline            = 3 * time.Second
)

func mcpActionName(action string) string {
	switch action {
	case "tools", "":
		return "tools"
	case "call":
		return "call"
	case "resources":
		return "resources"
	case "read_resource":
		return "read_resource"
	case "prompts":
		return "prompts"
	case "get_prompt":
		return "get_prompt"
	}
	return action
}

func mcpLimits(action string) (int, int, int) {
	switch action {
	case "tools", "call":
		return mcpToolFrameLimit, mcpToolResponseLimit, 24_000
	case "resources", "prompts":
		return mcpLargeFrameLimit, mcpLargeResponseLimit, mcpListVisible
	case "read_resource":
		return mcpLargeFrameLimit, mcpLargeResponseLimit, mcpResourceVisible
	case "get_prompt":
		return mcpLargeFrameLimit, mcpToolResponseLimit, mcpPromptVisible
	}
	return mcpToolFrameLimit, mcpToolResponseLimit, 24_000
}

func mcpSkipEscape(runes []rune, index *int) {
	next := *index + 1
	if next >= len(runes) {
		*index = next
		return
	}
	switch runes[next] {
	case '[':
		next++
		for next < len(runes) {
			character := runes[next]
			next++
			if character >= '@' && character <= '~' {
				break
			}
		}
	case ']':
		next++
		for next < len(runes) {
			character := runes[next]
			next++
			if character == '\u0007' {
				break
			}
			if character == '\u001b' && next < len(runes) && runes[next] == '\\' {
				next++
				break
			}
		}
	case '(', ')':
		next += 2
		if next > len(runes) {
			next = len(runes)
		}
	default:
		next++
	}
	*index = next - 1
}

func mcpSanitizeText(input string) string {
	runes := []rune(input)
	var output strings.Builder
	for index := 0; index < len(runes); index++ {
		character := runes[index]
		switch {
		case character == '\u001b':
			mcpSkipEscape(runes, &index)
		case character == '\r':
			if index+1 < len(runes) && runes[index+1] == '\n' {
				index++
			}
			output.WriteByte('\n')
		case character == '\n' || character == '\t':
			output.WriteRune(character)
		case unicode.IsControl(character):
			output.WriteRune('\uFFFD')
		default:
			output.WriteRune(character)
		}
	}
	return output.String()
}

func mcpBoundedString(value jsontext.Value, label string, limit int, required bool) (string, bool, error) {
	if text, ok := rawString(value); ok {
		if len(text) > limit || hasControl(text) {
			return "", false, failed("invalid MCP " + label)
		}
		return mcpSanitizeText(text), true, nil
	}
	if value.Kind() == 'n' && !required {
		return "", false, nil
	}
	if !required || value.Kind() == 'n' {
		return "", false, failed("invalid MCP " + label)
	}
	return "", false, failed("invalid MCP " + label)
}

func mcpValidURI(uri string) error {
	if uri == "" || len(uri) > mcpURILimit || hasControl(uri) || strings.ContainsRune(uri, '#') {
		return denied("invalid bounded MCP resource URI")
	}
	scheme, rest, found := strings.Cut(uri, ":")
	if !found {
		return denied("MCP resource URI must be absolute")
	}
	if scheme == "" || ((scheme[0] < 'a' || scheme[0] > 'z') && (scheme[0] < 'A' || scheme[0] > 'Z')) {
		return denied("invalid MCP resource URI scheme")
	}
	for _, b := range []byte(scheme[1:]) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '+' && b != '-' && b != '.' {
			return denied("invalid MCP resource URI scheme")
		}
	}
	if after, ok := strings.CutPrefix(rest, "//"); ok {
		authority := after
		if at := strings.IndexAny(authority, "/?"); at >= 0 {
			authority = authority[:at]
		}
		if authority == "" && scheme != "file" || strings.ContainsRune(authority, '@') {
			return denied("MCP resource URI cannot contain credentials or an empty authority")
		}
	}
	return nil
}

func mcpValidPrompt(name string) error {
	if name == "" || strings.TrimSpace(name) != name || len(name) > 128 || hasControl(name) {
		return denied("MCP prompt requires a trimmed name of 1-128 bytes without control characters")
	}
	return nil
}

func mcpValidateToolName(name string) error {
	if name == "" || len(name) > 64 || strings.Contains(name, "__") {
		return denied("invalid MCP tool identity")
	}
	for _, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '_' && b != '-' {
			return denied("invalid MCP tool identity")
		}
	}
	return nil
}

func mcpCompactSize(value jsontext.Value) (int, error) {
	compacted := value.Clone()
	if err := compacted.Compact(); err != nil {
		return 0, err
	}
	return len(compacted), nil
}

func mcpValidateCallArguments(value jsontext.Value) error {
	if _, ok := rawObject(value); !ok {
		return denied("invalid MCP tool arguments")
	}
	size, err := mcpCompactSize(value)
	if err != nil || size > mcpArgumentBytes {
		return denied("invalid MCP tool arguments")
	}
	return nil
}

func mcpValidatePromptArguments(value jsontext.Value) error {
	arguments, ok := rawObject(value)
	if !ok {
		return denied("MCP prompt arguments must be an object")
	}
	if len(arguments) > mcpPromptArgumentLimit {
		return denied("MCP prompt argument limit exceeded")
	}
	for name, item := range arguments {
		if name == "" || len(name) > 128 || hasControl(name) {
			return denied("invalid MCP prompt argument")
		}
		text, stringOK := rawString(item)
		if !stringOK {
			return denied("invalid MCP prompt argument")
		}
		if len(text) > 4096 {
			return denied("MCP prompt argument value exceeds budget")
		}
	}
	size, err := mcpCompactSize(value)
	if err != nil || size > mcpArgumentBytes {
		return denied("MCP prompt arguments exceed budget")
	}
	return nil
}

func mcpRejectCallFields(tool *string, uri, prompt string, toolArguments jsontext.Value, message string) error {
	empty := false
	if arguments, ok := rawObject(toolArguments); ok && len(arguments) == 0 {
		empty = true
	}
	if tool != nil || uri != "" || prompt != "" || !empty {
		return denied(message)
	}
	return nil
}

func mcpValidateOperation(action string, tool *string, uri, prompt string, toolArguments jsontext.Value) (string, error) {
	action = mcpActionName(action)
	if action == "tools" && tool != nil {
		action = "call"
	}
	switch action {
	case "tools":
		if err := mcpRejectCallFields(tool, uri, prompt, toolArguments, "MCP tools listing does not accept call fields"); err != nil {
			return "", err
		}
	case "call":
		if tool == nil {
			return "", denied("MCP call requires a tool")
		}
		if err := mcpValidateToolName(*tool); err != nil {
			return "", err
		}
		if uri != "" || prompt != "" {
			return "", denied("MCP call does not accept uri or prompt")
		}
		if err := mcpValidateCallArguments(toolArguments); err != nil {
			return "", err
		}
	case "resources", "prompts":
		if err := mcpRejectCallFields(tool, uri, prompt, toolArguments, "MCP catalog listing does not accept call fields"); err != nil {
			return "", err
		}
	case "read_resource":
		empty := false
		if arguments, ok := rawObject(toolArguments); ok && len(arguments) == 0 {
			empty = true
		}
		if tool != nil || prompt != "" || !empty {
			return "", denied("MCP resource read does not accept those fields")
		}
		if err := mcpValidURI(uri); err != nil {
			return "", err
		}
	case "get_prompt":
		if tool != nil || uri != "" {
			return "", denied("MCP prompt get does not accept those fields")
		}
		if err := mcpValidPrompt(prompt); err != nil {
			return "", err
		}
		if err := mcpValidatePromptArguments(toolArguments); err != nil {
			return "", err
		}
	default:
		return "", denied("unknown MCP action")
	}
	return action, nil
}

type mcpWire struct {
	output     *bufio.Reader
	remaining  int
	frameLimit int
	messages   int
}

func mcpSend(input io.Writer, value any) error {
	bytes, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return failed(err.Error())
	}
	if len(bytes) > mcpRequestLimit {
		return failed("MCP request exceeds budget")
	}
	bytes = append(bytes, '\n')
	if _, err := input.Write(bytes); err != nil {
		return ioFailure(err)
	}
	return nil
}

func (w *mcpWire) readFrame() ([]byte, error) {
	var data []byte
	for {
		if len(data) >= w.frameLimit || w.remaining == 0 {
			return nil, failed("MCP response budget exceeded")
		}
		if w.output.Buffered() == 0 {
			if _, err := w.output.Peek(1); err != nil {
				if err == io.EOF {
					return nil, failed("unexpected end of MCP stream")
				}
				return nil, ioFailure(err)
			}
		}
		buffered := w.output.Buffered()
		available, _ := w.output.Peek(buffered)
		take := min(len(available), w.remaining, w.frameLimit-len(data))
		if index := bytes.IndexByte(available[:take], '\n'); index >= 0 {
			data = append(data, available[:index]...)
			_, _ = w.output.Discard(index + 1)
			w.remaining -= index + 1
			return data, nil
		}
		data = append(data, available[:take]...)
		_, _ = w.output.Discard(take)
		w.remaining -= take
	}
}

func (w *mcpWire) request(input io.Writer, id uint64, method string, params any) (jsontext.Value, error) {
	if err := mcpSend(input, map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params}); err != nil {
		return nil, err
	}
	return w.response(input, id)
}

func mcpRejectServerMessage(input io.Writer, message map[string]jsontext.Value) error {
	if id, present := message["id"]; present {
		return mcpSend(input, map[string]any{
			"jsonrpc": "2.0", "id": id,
			"error": map[string]any{"code": -32601, "message": "client capability is not supported"},
		})
	}
	if method, ok := rawString(message["method"]); ok {
		switch method {
		case "notifications/tools/list_changed", "notifications/resources/list_changed", "notifications/prompts/list_changed":
			return failed("MCP catalog changed during request")
		}
	}
	return nil
}

func (w *mcpWire) response(input io.Writer, id uint64) (jsontext.Value, error) {
	for {
		w.messages++
		if w.messages > mcpMessageLimit {
			return nil, failed("MCP message limit exceeded")
		}
		line, err := w.readFrame()
		if err != nil {
			return nil, err
		}
		message, ok := rawObject(line)
		if !ok {
			return nil, failed("invalid MCP JSON envelope")
		}
		version, versionOK := rawString(message["jsonrpc"])
		if !versionOK || version != "2.0" {
			return nil, failed("invalid MCP envelope")
		}
		if _, present := message["method"]; present {
			if err := mcpRejectServerMessage(input, message); err != nil {
				return nil, err
			}
			continue
		}
		responseID, idOK := rawUint64(message["id"])
		if !idOK || responseID != id {
			return nil, failed("unexpected MCP response identity")
		}
		if _, present := message["error"]; present {
			return nil, failed("MCP server rejected request; no automatic replay")
		}
		result, present := message["result"]
		if !present {
			return nil, failed("MCP response lacks result")
		}
		return rawClone(result), nil
	}
}

func mcpBase64Value(b byte) (byte, bool) {
	switch {
	case b >= 'A' && b <= 'Z':
		return b - 'A', true
	case b >= 'a' && b <= 'z':
		return b - 'a' + 26, true
	case b >= '0' && b <= '9':
		return b - '0' + 52, true
	case b == '+':
		return 62, true
	case b == '/':
		return 63, true
	}
	return 0, false
}

func mcpCanonicalBase64End(bytesCount, padding int, last byte) bool {
	if padding != 0 && (bytesCount == 0 || (bytesCount+padding)%4 != 0) {
		return false
	}
	switch bytesCount % 4 {
	case 1:
		return false
	case 2:
		return last&15 == 0
	case 3:
		return last&3 == 0
	}
	return true
}

func mcpBase64Size(encoded string) (int, error) {
	if len(encoded) > 524_288 {
		return 0, failed("MCP resource blob exceeds 512 KiB encoded")
	}
	bytesCount, padding := 0, 0
	var last byte
	for _, b := range []byte(encoded) {
		if b == ' ' || b == '\t' || b == '\n' || b == '\r' || b == '\f' {
			continue
		}
		if b == '=' {
			padding++
			if padding > 2 {
				return 0, failed("invalid MCP resource base64")
			}
			continue
		}
		if padding != 0 {
			return 0, failed("invalid MCP resource base64")
		}
		value, ok := mcpBase64Value(b)
		if !ok {
			return 0, failed("invalid MCP resource base64")
		}
		last = value
		bytesCount++
	}
	if !mcpCanonicalBase64End(bytesCount, padding, last) {
		return 0, failed("invalid MCP resource base64")
	}
	return bytesCount * 3 / 4, nil
}

func mcpValidateToolCatalog(catalog jsontext.Value) (map[string]jsontext.Value, []jsontext.Value, error) {
	object, err := rawObjectValue(catalog, "MCP tool catalog")
	if err != nil {
		return nil, nil, failed("invalid MCP tool catalog")
	}
	if cursor, present := object["nextCursor"]; present && cursor.Kind() != 'n' {
		return nil, nil, failed("paginated MCP catalogs are not supported")
	}
	toolsRaw, present := object["tools"]
	tools, ok := rawArray(toolsRaw)
	if !present || !ok {
		return nil, nil, failed("invalid MCP tool catalog")
	}
	if len(tools) > mcpToolLimit {
		return nil, nil, failed("MCP catalog exceeds 32 tools")
	}
	names := map[string]bool{}
	for _, entryRaw := range tools {
		entry, ok := rawObject(entryRaw)
		if !ok {
			return nil, nil, failed("invalid MCP tool name")
		}
		name, ok := rawString(entry["name"])
		if !ok {
			return nil, nil, failed("invalid MCP tool name")
		}
		valid := name != "" && len(name) <= 64
		for _, b := range []byte(name) {
			if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '_' && b != '-' {
				valid = false
			}
		}
		schema, schemaOK := rawObject(entry["inputSchema"])
		schemaType, typeOK := rawString(schema["type"])
		if !valid || names[name] || !schemaOK || !typeOK || schemaType != "object" {
			return nil, nil, failed("invalid or duplicate MCP schema identity")
		}
		names[name] = true
	}
	return object, tools, nil
}

func mcpResourceList(result jsontext.Value) (any, error) {
	object, err := rawObjectValue(result, "MCP resource catalog")
	if err != nil {
		return nil, failed("invalid MCP resource catalog")
	}
	if cursor, present := object["nextCursor"]; present && cursor.Kind() != 'n' {
		return nil, failed("paginated MCP resource catalogs are not supported")
	}
	resourcesRaw, present := object["resources"]
	resources, ok := rawArray(resourcesRaw)
	if !present || !ok {
		return nil, failed("invalid MCP resource catalog")
	}
	if len(resources) > mcpResourceLimit {
		return nil, failed("MCP resource catalog exceeds 200 entries")
	}
	output := make([]any, 0, len(resources))
	for _, resourceRaw := range resources {
		resource, _ := rawObject(resourceRaw)
		uri, ok := rawString(resource["uri"])
		if !ok {
			return nil, failed("invalid MCP resource URI")
		}
		if err := mcpValidURI(uri); err != nil {
			return nil, failed("invalid MCP resource URI")
		}
		entry := map[string]any{"uri": uri}
		fields := []struct {
			name  string
			limit int
		}{{"name", mcpNameLimit}, {"description", mcpDescriptionLimit}, {"mimeType", mcpNameLimit}}
		for _, field := range fields {
			if raw, present := resource[field.name]; present {
				text, kept, err := mcpBoundedString(raw, field.name, field.limit, false)
				if err != nil {
					return nil, err
				}
				if kept {
					entry[field.name] = text
				}
			}
		}
		output = append(output, entry)
	}
	return map[string]any{"resources": output}, nil
}

func mcpResourceContents(result jsontext.Value) (any, error) {
	object, err := rawObjectValue(result, "MCP resource content")
	if err != nil {
		return nil, failed("invalid MCP resource content")
	}
	contentsRaw, present := object["contents"]
	contents, ok := rawArray(contentsRaw)
	if !present || !ok {
		return nil, failed("invalid MCP resource content")
	}
	if len(contents) == 0 || len(contents) > mcpResourceContent {
		return nil, failed("invalid MCP resource content count")
	}
	total := 0
	output := make([]any, 0, len(contents))
	for _, contentRaw := range contents {
		content, _ := rawObject(contentRaw)
		uri, ok := rawString(content["uri"])
		if !ok {
			return nil, failed("invalid MCP resource content URI")
		}
		if err := mcpValidURI(uri); err != nil {
			return nil, failed("invalid MCP resource content URI")
		}
		entry := map[string]any{"uri": uri}
		if raw, present := content["mimeType"]; present {
			text, kept, err := mcpBoundedString(raw, "resource mimeType", mcpNameLimit, false)
			if err != nil {
				return nil, err
			}
			if kept {
				entry["mimeType"] = text
			}
		}
		textRaw, hasText := content["text"]
		blobRaw, hasBlob := content["blob"]
		switch {
		case hasText && !hasBlob:
			text, ok := rawString(textRaw)
			if !ok {
				return nil, failed("invalid MCP resource content payload")
			}
			if len(text) > mcpResourceTextLimit {
				return nil, failed("MCP resource text exceeds 256 KiB")
			}
			total += len(text)
			if total > mcpResourceTextLimit {
				return nil, failed("MCP resource text exceeds 256 KiB")
			}
			entry["text"] = mcpSanitizeText(text)
		case !hasText && hasBlob:
			blob, ok := rawString(blobRaw)
			if !ok {
				return nil, failed("invalid MCP resource content payload")
			}
			size, err := mcpBase64Size(blob)
			if err != nil {
				return nil, err
			}
			entry["blob"] = fmt.Sprintf("<blob omitted: %d bytes>", size)
		case !hasText && !hasBlob:
			return nil, failed("MCP resource content lacks text or blob")
		default:
			return nil, failed("invalid MCP resource content payload")
		}
		output = append(output, entry)
	}
	return map[string]any{"contents": output}, nil
}

func mcpPromptArgument(value jsontext.Value) (any, error) {
	argument, _ := rawObject(value)
	name, ok := rawString(argument["name"])
	if !ok || name == "" || len(name) > 128 || hasControl(name) {
		return nil, failed("invalid MCP prompt argument name")
	}
	item := map[string]any{"name": name}
	if raw, present := argument["description"]; present {
		text, kept, err := mcpBoundedString(raw, "prompt argument description", mcpDescriptionLimit, false)
		if err != nil {
			return nil, err
		}
		if kept {
			item["description"] = text
		}
	}
	if raw, present := argument["required"]; present {
		required, ok := rawBool(raw)
		if !ok {
			return nil, failed("invalid MCP prompt argument flag")
		}
		item["required"] = required
	}
	return item, nil
}

func mcpPromptArguments(value jsontext.Value) ([]any, error) {
	arguments, ok := rawArray(value)
	if !ok {
		return nil, failed("invalid MCP prompt arguments")
	}
	if len(arguments) > mcpPromptArgumentLimit {
		return nil, failed("MCP prompt argument limit exceeded")
	}
	output := make([]any, 0, len(arguments))
	for _, argument := range arguments {
		item, err := mcpPromptArgument(argument)
		if err != nil {
			return nil, err
		}
		output = append(output, item)
	}
	return output, nil
}

func mcpPromptList(result jsontext.Value) (any, error) {
	object, err := rawObjectValue(result, "MCP prompt catalog")
	if err != nil {
		return nil, failed("invalid MCP prompt catalog")
	}
	if cursor, present := object["nextCursor"]; present && cursor.Kind() != 'n' {
		return nil, failed("paginated MCP prompt catalogs are not supported")
	}
	promptsRaw, present := object["prompts"]
	prompts, ok := rawArray(promptsRaw)
	if !present || !ok {
		return nil, failed("invalid MCP prompt catalog")
	}
	if len(prompts) > mcpPromptLimit {
		return nil, failed("MCP prompt catalog exceeds 200 entries")
	}
	output := make([]any, 0, len(prompts))
	for _, promptRaw := range prompts {
		prompt, _ := rawObject(promptRaw)
		name, ok := rawString(prompt["name"])
		if !ok || mcpValidPrompt(name) != nil {
			return nil, failed("invalid MCP prompt name")
		}
		entry := map[string]any{"name": name}
		if raw, present := prompt["description"]; present {
			text, kept, err := mcpBoundedString(raw, "prompt description", mcpDescriptionLimit, false)
			if err != nil {
				return nil, err
			}
			if kept {
				entry["description"] = text
			}
		}
		if raw, present := prompt["arguments"]; present {
			arguments, err := mcpPromptArguments(raw)
			if err != nil {
				return nil, err
			}
			entry["arguments"] = arguments
		}
		output = append(output, entry)
	}
	return map[string]any{"prompts": output}, nil
}

func mcpPromptResult(result jsontext.Value) (any, error) {
	object, err := rawObjectValue(result, "MCP prompt result")
	if err != nil {
		return nil, failed("invalid MCP prompt messages")
	}
	output := map[string]any{}
	if raw, present := object["description"]; present {
		text, kept, err := mcpBoundedString(raw, "prompt description", mcpDescriptionLimit, false)
		if err != nil {
			return nil, err
		}
		if kept {
			output["description"] = text
		}
	}
	messagesRaw, present := object["messages"]
	messages, ok := rawArray(messagesRaw)
	if !present || !ok {
		return nil, failed("invalid MCP prompt messages")
	}
	if len(messages) > mcpPromptMessageLimit {
		return nil, failed("MCP prompt exceeds 16 messages")
	}
	total := 0
	bounded := make([]any, 0, len(messages))
	for _, messageRaw := range messages {
		message, _ := rawObject(messageRaw)
		role, ok := rawString(message["role"])
		if !ok || role != "user" && role != "assistant" {
			return nil, failed("invalid MCP prompt role")
		}
		content, _ := rawObject(message["content"])
		contentType, typeOK := rawString(content["type"])
		if !typeOK || contentType != "text" {
			return nil, failed("unsupported MCP prompt content type")
		}
		text, ok := rawString(content["text"])
		if !ok {
			return nil, failed("invalid MCP prompt text")
		}
		if len(text) > mcpPromptMessageBytes {
			return nil, failed("MCP prompt message exceeds 32 KiB")
		}
		total += len(text)
		if total > mcpPromptTextLimit {
			return nil, failed("MCP prompt text exceeds 64 KiB")
		}
		bounded = append(bounded, map[string]any{
			"role": role, "content": map[string]any{"type": "text", "text": mcpSanitizeText(text)},
		})
	}
	output["messages"] = bounded
	return output, nil
}

func mcpCheckCallResult(result jsontext.Value) error {
	object, err := rawObjectValue(result, "MCP result")
	if err != nil {
		return failed("invalid MCP result content")
	}
	contentRaw, present := object["content"]
	content, ok := rawArray(contentRaw)
	if !present || !ok {
		return failed("invalid MCP result content")
	}
	for _, itemRaw := range content {
		item, ok := rawObject(itemRaw)
		typeName, typeOK := rawString(item["type"])
		_, textOK := rawString(item["text"])
		if !ok || !typeOK || typeName != "text" || !textOK {
			return failed("unsupported MCP content type; no automatic replay")
		}
	}
	if flag, present := object["isError"]; present {
		if _, ok := rawBool(flag); !ok {
			return failed("invalid MCP isError flag")
		}
	}
	return nil
}

func mcpToolsAction(wire *mcpWire, input io.Writer, tool *string, toolArguments, expectedSchema jsontext.Value) (jsontext.Value, error) {
	catalog, err := wire.request(input, 2, "tools/list", map[string]any{})
	if err != nil {
		return nil, err
	}
	object, tools, err := mcpValidateToolCatalog(catalog)
	if err != nil {
		return nil, err
	}
	if tool == nil {
		return catalog, nil
	}
	var schema jsontext.Value
	for _, entryRaw := range tools {
		entry, _ := rawObject(entryRaw)
		name, _ := rawString(entry["name"])
		if name == *tool {
			schema = entryRaw
			break
		}
	}
	if schema == nil {
		return nil, failed("unknown MCP tool")
	}
	if len(expectedSchema) == 0 || !mcpRawEqual(expectedSchema, schema) {
		return nil, failed("MCP schema changed; list again before calling")
	}
	_ = object
	result, err := wire.request(input, 3, "tools/call", map[string]any{"name": *tool, "arguments": toolArguments})
	if err != nil {
		return nil, err
	}
	if err := mcpCheckCallResult(result); err != nil {
		return nil, err
	}
	return result, nil
}

func mcpRawEqual(left, right jsontext.Value) bool {
	a, b := left.Clone(), right.Clone()
	if a.Canonicalize() != nil || b.Canonicalize() != nil {
		return false
	}
	return bytes.Equal(a, b)
}

func mcpCapability(action string, initialized jsontext.Value) bool {
	initializedObject, ok := rawObject(initialized)
	if !ok {
		return false
	}
	capabilities, ok := rawObject(initializedObject["capabilities"])
	if !ok {
		return false
	}
	field := "tools"
	switch action {
	case "resources", "read_resource":
		field = "resources"
	case "prompts", "get_prompt":
		field = "prompts"
	}
	_, ok = rawObject(capabilities[field])
	return ok
}

func mcpSession(input io.Writer, wire *mcpWire, operation Operation, action string, tool *string,
	toolArguments, expectedSchema jsontext.Value, uri, prompt string) (Output, error) {
	if err := mcpSend(input, map[string]any{
		"jsonrpc": "2.0", "id": 1, "method": "initialize",
		"params": map[string]any{
			"protocolVersion": mcpProtocolVersion,
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "spore", "version": mcpVersion},
		},
	}); err != nil {
		return Output{}, err
	}
	initialized, err := wire.response(input, 1)
	if err != nil {
		return Output{}, err
	}
	initializedObject, _ := rawObject(initialized)
	version, _ := rawString(initializedObject["protocolVersion"])
	if version != mcpProtocolVersion {
		return Output{}, failed("unsupported MCP version")
	}
	if !mcpCapability(action, initialized) {
		return Output{}, failed("MCP server lacks the requested capability")
	}
	if err := mcpSend(input, map[string]any{"jsonrpc": "2.0", "method": "notifications/initialized"}); err != nil {
		return Output{}, err
	}
	var result jsontext.Value
	switch action {
	case "tools", "call":
		result, err = mcpToolsAction(wire, input, tool, toolArguments, expectedSchema)
	case "resources":
		var raw jsontext.Value
		raw, err = wire.request(input, 2, "resources/list", map[string]any{})
		if err == nil {
			var normalized any
			normalized, err = mcpResourceList(raw)
			if err == nil {
				result, err = rawValue(normalized)
			}
		}
	case "read_resource":
		var raw jsontext.Value
		raw, err = wire.request(input, 2, "resources/read", map[string]any{"uri": uri})
		if err == nil {
			var normalized any
			normalized, err = mcpResourceContents(raw)
			if err == nil {
				result, err = rawValue(normalized)
			}
		}
	case "prompts":
		var raw jsontext.Value
		raw, err = wire.request(input, 2, "prompts/list", map[string]any{})
		if err == nil {
			var normalized any
			normalized, err = mcpPromptList(raw)
			if err == nil {
				result, err = rawValue(normalized)
			}
		}
	case "get_prompt":
		var raw jsontext.Value
		raw, err = wire.request(input, 2, "prompts/get", map[string]any{"name": prompt, "arguments": toolArguments})
		if err == nil {
			var normalized any
			normalized, err = mcpPromptResult(raw)
			if err == nil {
				result, err = rawValue(normalized)
			}
		}
	}
	if err != nil {
		return Output{}, err
	}
	text, err := json.Marshal(result, json.Deterministic(true))
	if err != nil {
		return Output{}, failed(err.Error())
	}
	_, _, visible := mcpLimits(action)
	if len(text) > visible {
		return Output{}, failed("MCP visible output exceeds budget; no automatic replay")
	}
	exitCode := 0
	if resultObject, ok := rawObject(result); ok {
		if flag, present := resultObject["isError"]; present {
			if value, ok := rawBool(flag); ok && value {
				exitCode = 1
			}
		}
	}
	return Output{Stdout: string(text), ExitCode: exitCode}, nil
}

func runMCP(ctx, lifetime context.Context, profile *Profile, operation Operation) (Output, error) {
	if operation.Kind != OpMCP {
		return Output{}, failed("invalid MCP operation")
	}
	if !filepath.IsAbs(operation.Program) || len(operation.Arguments) > 64 {
		return Output{}, denied("invalid approved MCP command or arguments")
	}
	for _, argument := range operation.Arguments {
		if len(argument) > 4096 || strings.ContainsRune(argument, 0) {
			return Output{}, denied("invalid approved MCP command or arguments")
		}
	}
	toolArguments := operation.ToolArguments
	if len(toolArguments) == 0 {
		toolArguments = jsontext.Value("{}")
	}
	action, err := mcpValidateOperation(operation.Action, operation.Tool, operation.URI, operation.Prompt, toolArguments)
	if err != nil {
		return Output{}, err
	}
	if ctx.Err() != nil || lifetime.Err() != nil {
		return Output{}, ErrCancelled
	}
	frameLimit, responseLimit, _ := mcpLimits(action)
	expectedSchema := operation.ExpectedSchema
	hasSchema := len(expectedSchema) > 0
	if action == "call" && (operation.Tool == nil || !hasSchema) {
		return Output{}, denied("MCP call requires the current listed schema")
	}
	home, err := privateDirectory(profile.Scratch, "spore-mcp-")
	if err != nil {
		return Output{}, ioFailure(err)
	}
	failHome := func(err error) (Output, error) {
		cleanup.RemoveAll(home)
		return Output{}, err
	}
	stdinRead, stdinWrite, err := os.Pipe()
	if err != nil {
		return failHome(ioFailure(err))
	}
	stdoutRead, stdoutWrite, err := os.Pipe()
	if err != nil {
		cleanup.Close(stdinRead)
		cleanup.Close(stdinWrite)
		return failHome(ioFailure(err))
	}
	command := exec.Command(operation.Program, slices.Clone(operation.Arguments)...)
	command.Dir = profile.Workspace
	command.Env = []string{"PATH=/usr/bin:/bin", "HOME=" + home, "TMPDIR=" + home}
	command.Stdin = stdinRead
	command.Stdout = stdoutWrite
	command.Stderr = nil
	group, err := start(command, profile.Limits)
	cleanup.Close(stdinRead)
	cleanup.Close(stdoutWrite)
	if err != nil {
		cleanup.Close(stdinWrite)
		cleanup.Close(stdoutRead)
		return failHome(err)
	}
	pid := command.Process.Pid
	waitDone := make(chan struct{})
	go func() {
		_ = command.Wait()
		close(waitDone)
	}()
	wire := &mcpWire{output: bufio.NewReader(stdoutRead), remaining: responseLimit, frameLimit: frameLimit}
	type sessionResult struct {
		output Output
		err    error
	}
	resultCh := make(chan sessionResult, 1)
	go func() {
		output, err := mcpSession(stdinWrite, wire, operation, action, operation.Tool, toolArguments, expectedSchema, operation.URI, operation.Prompt)
		resultCh <- sessionResult{output, err}
	}()
	var result sessionResult
	sessionDone := false
	timer := time.NewTimer(mcpDeadline)
	select {
	case result = <-resultCh:
		sessionDone = true
		if ctx.Err() != nil || lifetime.Err() != nil {
			result = sessionResult{err: ErrCancelled}
		}
	case <-ctx.Done():
		result = sessionResult{err: ErrCancelled}
	case <-lifetime.Done():
		result = sessionResult{err: ErrCancelled}
	case <-timer.C:
		result = sessionResult{err: failed("MCP deadline exceeded; effects may be uncertain and will not be replayed")}
	}
	timer.Stop()
	cleanup.Close(stdinWrite)
	if !sessionDone {
		_ = command.Process.Kill()
		cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
		cleanup.Close(stdoutRead)
		select {
		case <-waitDone:
		case <-time.After(time.Second):
		}
	} else {
		select {
		case <-waitDone:
		case <-time.After(100 * time.Millisecond):
			_ = command.Process.Kill()
			cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
			cleanup.Close(stdoutRead)
			select {
			case <-waitDone:
			case <-time.After(time.Second):
			}
		}
	}
	cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
	cleanup.Close(stdoutRead)
	group.close()
	cleanup.RemoveAll(home)
	if !sessionDone {
		select {
		case <-resultCh:
		case <-time.After(100 * time.Millisecond):
		}
	}
	return result.output, result.err
}
