// Direct Pi-style tools with host-owned filesystem, receipts and execution.
package tools

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"strings"
	"sync"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Compose makes the tools for one composition and Pi metadata.
func Compose(composition agent.Composition, metadata jsontext.Value) ([]agent.Tool, error) {
	shared := &receiptsBox{book: newReceiptBook()}
	shared.book.ExplicitEditsOnly = composition.Source("tools") == agent.SourceSlim
	metadataMap, ok := jsonParseObject(metadata)
	if !ok {
		return nil, errors.New("invalid embedded Spore tool definitions")
	}
	toolsValue, ok := metadataMap["tools"]
	if !ok {
		return nil, errors.New("invalid embedded Spore tool definitions")
	}
	var piDefinitions []models.ToolDefinition
	if err := json.Unmarshal(toolsValue, &piDefinitions); err != nil {
		return nil, errors.New("invalid embedded Spore tool definitions")
	}
	var out []agent.Tool
	for _, name := range []string{"read", "write", "edit", "bash", "search", "ast_search"} {
		var found *models.ToolDefinition
		for index := range piDefinitions {
			if piDefinitions[index].Name == name {
				found = &piDefinitions[index]
				break
			}
		}
		native := &Builtin{name: name, receipts: shared, legacyWriteOutput: composition.Source("tool_output") == agent.SourceSlim}
		if found == nil {
			if composition.Source("tools") == agent.SourceRegular {
				out = append(out, native)
			}
			continue
		}
		out = append(out, &ComposedTool{
			native: native, composition: composition, definition: *found,
		})
	}
	return out, nil
}

type ComposedTool struct {
	native      *Builtin
	composition agent.Composition
	definition  models.ToolDefinition
}

func (c *ComposedTool) Definition() models.ToolDefinition {
	if c.composition.Source("tool_schemas") == agent.SourceSlim {
		return c.definition
	}
	return c.native.Definition()
}

func (c *ComposedTool) ReadOnly() bool { return c.native.ReadOnly() }

func (c *ComposedTool) ParallelSafe() bool {
	return c.composition.Source("tools") == agent.SourceRegular &&
		c.composition.Source("tool_output") == agent.SourceRegular &&
		c.native.ParallelSafe()
}

func (c *ComposedTool) PromptSnippet() string {
	if c.composition.Source("tools") == agent.SourceRegular &&
		c.composition.Source("tool_schemas") == agent.SourceRegular {
		return c.native.PromptSnippet()
	}
	return ""
}

func (c *ComposedTool) ResetSession() { c.native.ResetSession() }

func (c *ComposedTool) Execute(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error) {
	nativeArgs, err := prepareArguments(c.native.name, arguments)
	if err != nil {
		return "", err
	}
	if c.native.name == "read" {
		if _, hasFiles := nativeArgs["files"]; hasFiles {
			return c.native.executeMap(ctx, nativeArgs, environment)
		}
	}
	if c.composition.Source("tools") == agent.SourceRegular {
		return c.executeSpore(ctx, nativeArgs, environment)
	}
	if c.native.name == "edit" {
		if _, hasFiles := nativeArgs["files"]; hasFiles {
			return "", denied("spore-slim edit supports one path. Use spore-regular for files[].")
		}
	}
	outputPi := c.composition.Source("tool_output") == agent.SourceSlim
	if c.native.name == "read" && outputPi {
		return c.readPi(ctx, nativeArgs, environment)
	}
	path := ""
	if value, ok := nativeArgs["path"]; ok {
		if text, ok := jsonAsString(value); ok {
			path = text
		}
	}
	key := receiptKey(environment, path)
	args := jmap{}
	for name, value := range nativeArgs {
		args[name] = value
	}
	if c.native.name == "bash" && outputPi {
		args["reduce_output"] = jsonBoolValue(false)
	}
	capture := &shellCapture{inner: environment}
	output, err := c.native.executeMap(ctx, args, capture)
	if err != nil {
		return "", err
	}
	captureLine := ""
	for _, line := range rustLines(output) {
		if strings.HasPrefix(line, "Private raw capture: ") {
			captureLine = line
			break
		}
	}
	if c.native.name == "write" {
		content := ""
		if value, ok := nativeArgs["content"]; ok {
			content, _ = jsonAsString(value)
		}
		c.recordWrittenContent(key, content)
	}
	if !outputPi {
		return output, nil
	}
	if c.native.name == "write" || c.native.name == "edit" {
		return c.piMutationReply(key, path)
	}
	captured, ok := capture.result()
	if !ok {
		return "", failed("Spore shell produced no execution result.")
	}
	plain := captured.Stdout + captured.Stderr
	text, truncated := agent.PiTruncate(plain, true)
	if truncated {
		// Shell may have issued read receipts before the Pi output cap.
		// Conservatively revoke them rather than authorize invisible text.
		c.native.ResetSession()
		text += "\n[Spore output limit reached. The host retains the full capture. Reread a smaller range before editing.]"
	}
	if captureLine != "" {
		text += "\n" + captureLine
	}
	return text, nil
}

func (c *ComposedTool) executeSpore(ctx context.Context, nativeArgs jmap, environment sandbox.Environment) (string, error) {
	output, err := c.native.executeMap(ctx, nativeArgs, environment)
	if err != nil {
		return "", err
	}
	if c.composition.Source("tool_output") == agent.SourceRegular {
		return output, nil
	}
	pending := c.takeReceipts(nativeArgs, environment)
	if ctx.Err() != nil {
		return "", failed("cancelled")
	}
	text, truncated := agent.PiTruncate(output, true)
	if !truncated {
		c.native.receipts.mu.Lock()
		for _, item := range pending {
			c.native.receipts.book.restore(item.key, item.receipts, item.event)
		}
		c.native.receipts.mu.Unlock()
	}
	return text, nil
}

type pendingReceipts struct {
	key      string
	event    uint64
	receipts []receipt
}

func (c *ComposedTool) takeReceipts(nativeArgs jmap, environment sandbox.Environment) []pendingReceipts {
	if c.native.name != "read" && c.native.name != "write" && c.native.name != "edit" {
		return nil
	}
	var paths []string
	if c.native.name == "edit" {
		if value, ok := nativeArgs["files"]; ok {
			if files, ok := jsonParseArray(value); ok {
				for _, raw := range files {
					if file, ok := jsonParseObject(raw); ok {
						if pathValue, ok := file["path"]; ok {
							if path, ok := jsonAsString(pathValue); ok {
								paths = append(paths, path)
							}
						}
					}
				}
			}
		}
	} else if value, ok := nativeArgs["path"]; ok {
		if path, ok := jsonAsString(value); ok {
			paths = append(paths, path)
		}
	}
	c.native.receipts.mu.Lock()
	defer c.native.receipts.mu.Unlock()
	var out []pendingReceipts
	for _, path := range paths {
		key := receiptKey(environment, path)
		receipts, event := c.native.receipts.book.beginMutation(key)
		out = append(out, pendingReceipts{key, event, receipts})
	}
	return out
}

func (c *ComposedTool) piMutationReply(key, path string) (string, error) {
	if c.native.name == "write" {
		return "Successfully wrote to " + path, nil
	}
	// Hidden host post-edit previews must not grant edit rights.
	c.native.receipts.mu.Lock()
	c.native.receipts.book.beginMutation(key)
	c.native.receipts.mu.Unlock()
	return "Successfully replaced text in " + path, nil
}

func (c *ComposedTool) readPi(ctx context.Context, args jmap, environment sandbox.Environment) (string, error) {
	if args == nil {
		return "", denied("read requires an object")
	}
	for _, key := range mapKeysSorted(args) {
		if key != "path" && key != "offset" && key != "limit" {
			return "", denied("unknown read argument")
		}
	}
	pathValue, ok := args["path"]
	if !ok {
		return "", denied("read requires string path")
	}
	path, ok := jsonAsString(pathValue)
	if !ok {
		return "", denied("read requires string path")
	}
	start, err := positiveArgument(args, "offset", 1)
	if err != nil {
		return "", err
	}
	limit, err := positiveArgument(args, "limit", uint64(math.MaxUint64))
	if err != nil {
		return "", err
	}
	if start > math.MaxInt {
		return "", denied("offset is too large")
	}
	lineLimit := math.MaxInt
	if limit <= math.MaxInt {
		lineLimit = int(limit)
	}
	key := receiptKey(environment, path)
	event := c.native.beginPlainReceipt(key)
	output, err := environment.Execute(ctx, sandbox.Operation{
		Kind: sandbox.OpReadRawSlice, Path: path, Offset: int(start),
		Limit: lineLimit,
	})
	if err != nil {
		return "", err
	}
	if output.ExitCode != 0 || output.Truncated {
		return "", failed("The Spore read snapshot is unavailable.")
	}
	snapshot, ok := jsonParseObject(jsontext.Value(output.Stdout))
	if !ok {
		return "", failed("invalid read snapshot")
	}
	textValue, ok := snapshot["text"]
	if !ok {
		return "", failed("invalid read text")
	}
	text, ok := jsonAsString(textValue)
	if !ok {
		return "", failed("invalid read text")
	}
	lineCount, err := snapshotCount(snapshot, "lines")
	if err != nil {
		return "", err
	}
	plainLines, err := snapshotCount(snapshot, "plain_lines")
	if err != nil {
		return "", err
	}
	if start > lineCount {
		return "", failed(fmt.Sprintf("Offset %d is beyond end of file (%d lines total)", start, lineCount))
	}
	end := uint64(0)
	if limit > uint64(math.MaxUint64)-(start-1) {
		end = uint64(math.MaxUint64)
	} else {
		end = start - 1 + limit
	}
	end = min(end, lineCount)
	shown, truncated := agent.PiTruncate(text, false)
	count := uint64(shownLineCount(text, shown))
	if ctx.Err() == nil && count > 0 {
		last := min(start+count-1, plainLines)
		if last >= start || text == "" && start == 1 {
			versionValue, ok := snapshot["version"]
			if !ok {
				return "", failed("invalid read version")
			}
			version, ok := jsonAsString(versionValue)
			if !ok {
				return "", failed("invalid read version")
			}
			c.native.receipts.mu.Lock()
			c.native.receipts.book.recordRead(key, receipt{version, start, last}, event)
			c.native.receipts.mu.Unlock()
		}
	}
	if truncated && count == 0 {
		shown = fmt.Sprintf("[Line %d exceeds 50KB limit; no partial-line edit receipt granted.]", start)
	} else {
		shown += continuationNotice(truncated, start, uint64(count), end, lineCount)
	}
	if ctx.Err() != nil {
		return "", failed("cancelled")
	}
	return shown, nil
}

func (c *ComposedTool) recordWrittenContent(key, content string) {
	const maxReceiptBytes = 50 * 1024
	hash := sha256.Sum256([]byte(content))
	version := hex.EncodeToString(hash[:])
	c.native.receipts.mu.Lock()
	defer c.native.receipts.mu.Unlock()
	_, event := c.native.receipts.book.beginMutation(key)
	lines := uint64(len(rustLines(content)))
	if len(content) > maxReceiptBytes || lines > readLineCap || strings.ContainsRune(content, 0) {
		return
	}
	c.native.receipts.book.recordRead(key, receipt{version, 1, lines}, event)
}

func shownLineCount(text, shown string) int {
	if text == "" {
		return 1
	}
	if shown == "" {
		return 0
	}
	count := strings.Count(shown, "\n")
	if !strings.HasSuffix(shown, "\n") {
		count++
	}
	return count
}

func continuationNotice(truncated bool, start, count, end, lineCount uint64) string {
	if truncated {
		return fmt.Sprintf("\n\n[Showing lines %d-%d of %d. Use offset=%d to continue.]", start, start+count-1, lineCount, start+count)
	}
	if end < lineCount {
		return fmt.Sprintf("\n\n[%d more lines in file. Use offset=%d to continue.]", lineCount-end, end+1)
	}
	return ""
}

func positiveArgument(args jmap, name string, fallback uint64) (uint64, error) {
	value, ok := args[name]
	if !ok {
		return fallback, nil
	}
	number, ok := jsonAsUint(value)
	if !ok || number == 0 {
		return 0, denied(name + " must be a positive whole number")
	}
	return number, nil
}

func snapshotCount(snapshot jmap, field string) (uint64, error) {
	value, ok := snapshot[field]
	if !ok {
		return 0, failed("invalid read line count")
	}
	number, ok := jsonAsUint(value)
	if !ok {
		return 0, failed("invalid read line count")
	}
	return number, nil
}

type shellCapture struct {
	inner    sandbox.Environment
	mu       sync.Mutex
	captured *sandbox.Output
}

func (s *shellCapture) Isolation() sandbox.Isolation { return s.inner.Isolation() }
func (s *shellCapture) Workspace() string            { return s.inner.Workspace() }
func (s *shellCapture) CaptureDirectory() (string, string) {
	return s.inner.CaptureDirectory()
}
func (s *shellCapture) Quota() sandbox.QuotaReport { return s.inner.Quota() }

func (s *shellCapture) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	shell := operation.Kind == sandbox.OpShell || operation.Kind == sandbox.OpInspect
	output, err := s.inner.Execute(ctx, operation)
	if shell {
		copied := output
		s.mu.Lock()
		s.captured = &copied
		s.mu.Unlock()
	}
	return output, err
}

func (s *shellCapture) result() (sandbox.Output, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.captured == nil {
		return sandbox.Output{}, false
	}
	return *s.captured, true
}

func (s *shellCapture) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return nil, denied("this environment does not support persistent code workers")
}

func (s *shellCapture) Shutdown() error { return nil }
