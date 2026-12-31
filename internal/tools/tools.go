// Built-in tools behind execution contracts.

package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math"
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	previewMarkerReserve  = 64
	structuredStdoutLimit = 50 * 1024
)

func pushPreview(out *strings.Builder, text string, limit int) {
	if len(text) <= limit {
		out.WriteString(text)
		return
	}
	tail := max(limit-previewMarkerReserve, 0)
	start := max(len(text)-tail, 0)
	for start < len(text) && !utf8.RuneStart(text[start]) {
		start++
	}
	fmt.Fprintf(out, "[preview truncated: first %d bytes omitted]\n", start)
	out.WriteString(text[start:])
}

type shellStatus int

const (
	shellOK shellStatus = iota
	shellNoMatch
	shellSigPipe
	shellFailed
)

func (s shellStatus) label() string {
	switch s {
	case shellOK:
		return "ok"
	case shellNoMatch:
		return "no_match"
	case shellSigPipe:
		return "sigpipe"
	}
	return "failed"
}

func commandContains(command, phrase string) bool {
	offset := 0
	for {
		index := strings.Index(command[offset:], phrase)
		if index < 0 {
			return false
		}
		index += offset
		word := func(r rune, ok bool) bool {
			return ok && (r >= '0' && r <= '9' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r == '_')
		}
		before, beforeSize := utf8.DecodeLastRuneInString(command[:index])
		beforeOK := index > 0 && beforeSize > 0
		after, afterSize := utf8.DecodeRuneInString(command[index+len(phrase):])
		afterOK := index+len(phrase) < len(command) && afterSize > 0
		if !word(before, beforeOK) && !word(after, afterOK) {
			return true
		}
		offset = index + 1
	}
}

const sleepPollingMessage = "Use blocking jobs start for long-running work. Sleep-polling is not allowed."

func isEnvAssignment(word string) bool {
	name, _, found := strings.Cut(word, "=")
	if !found || name == "" {
		return false
	}
	for _, b := range []byte(name) {
		word := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9' || b == '_'
		if !word {
			return false
		}
	}
	return true
}

func sleepSeconds(value string) (uint64, bool) {
	split := 0
	for split < len(value) && value[split] >= '0' && value[split] <= '9' {
		split++
	}
	number, err := strconv.ParseUint(value[:split], 10, 64)
	if err != nil {
		return 0, false
	}
	multiplier := uint64(0)
	switch value[split:] {
	case "", "s":
		multiplier = 1
	case "m":
		multiplier = 60
	case "h":
		multiplier = 3_600
	default:
		return 0, false
	}
	if number > ^uint64(0)/multiplier {
		return 0, false
	}
	return number * multiplier, true
}

func tailFollows(segment string) bool {
	for _, stage := range strings.Split(asciiLower(segment), "|") {
		words := strings.Fields(stage)
		index := 0
		program := ""
		if len(words) > 0 {
			program = words[0]
			index = 1
		}
		for index < len(words) && isEnvAssignment(program) {
			program = words[index]
			index++
		}
		if slash := strings.LastIndexByte(program, '/'); slash >= 0 {
			program = program[slash+1:]
		}
		if program != "tail" {
			continue
		}
		for _, word := range words[index:] {
			if word == "-f" || word == "-F" || word == "--follow" || strings.HasPrefix(word, "--follow=") {
				return true
			}
		}
	}
	return false
}

func asciiLower(text string) string {
	bytes := []byte(text)
	for i, b := range bytes {
		if b >= 'A' && b <= 'Z' {
			bytes[i] = b + 32
		}
	}
	return string(bytes)
}

func sleepPollingDenied(command string) bool {
	normalized := strings.ReplaceAll(command, "&&", ";")
	normalized = strings.ReplaceAll(normalized, "||", ";")
	segments := strings.FieldsFunc(normalized, func(r rune) bool { return r == ';' || r == '\n' })
	hasSleep := false
	for _, segment := range segments {
		words := strings.Fields(segment)
		index := 0
		program := ""
		if len(words) > 0 {
			program = words[0]
			index = 1
		}
		for index < len(words) && isEnvAssignment(program) {
			program = words[index]
			index++
		}
		if program == "sleep" || strings.HasSuffix(program, "/sleep") {
			hasSleep = true
			if index < len(words) {
				if seconds, ok := sleepSeconds(words[index]); ok && seconds >= 60 {
					return true
				}
			}
		}
	}
	if !hasSleep {
		return false
	}
	lower := asciiLower(command)
	if strings.Contains(lower, ".complete") || strings.Contains(lower, "test -f") ||
		strings.Contains(lower, "pgrep") || strings.Contains(lower, "ps -p") ||
		strings.Contains(lower, "kill -0") {
		return true
	}
	for _, segment := range segments {
		if tailFollows(segment) {
			return true
		}
		words := strings.Fields(segment)
		index := 0
		program := ""
		if len(words) > 0 {
			program = words[0]
			index = 1
		}
		for index < len(words) && isEnvAssignment(program) {
			program = words[index]
			index++
		}
		if program == "ls" {
			for _, word := range words[index:] {
				if strings.Contains(word, "runs") {
					return true
				}
			}
		}
	}
	return false
}

func shellStatusOf(command string, exitCode int, stderr string) shellStatus {
	switch exitCode {
	case 0:
		return shellOK
	case 141:
		return shellSigPipe
	case 1:
		if stderr == "" && (SearchOnly(command) || SearchPipelineOnly(command)) {
			return shellNoMatch
		}
	}
	return shellFailed
}

var testMarkers = []string{
	"pytest", "cargo test", "go test", "npm test", "pnpm test", "yarn test",
	"bun test", "make test", "ansible-test",
}

func testCommand(command string) bool {
	for _, phrase := range testMarkers {
		if commandContains(command, phrase) {
			return true
		}
	}
	return false
}

func fileReadCommand(command string) bool {
	for _, segment := range strings.FieldsFunc(command, func(r rune) bool {
		return r == ';' || r == '&' || r == '|'
	}) {
		words := strings.Fields(segment)
		if len(words) == 0 {
			continue
		}
		program := words[0]
		if program != "cat" && program != "sed" && program != "head" && program != "tail" {
			continue
		}
		if program == "sed" && strings.Contains(segment, "-i") {
			continue
		}
		for _, word := range words[1:] {
			if strings.HasPrefix(word, "-") || strings.HasPrefix(word, "'") || strings.HasPrefix(word, `"`) {
				continue
			}
			if allDigits(word) {
				continue
			}
			return true
		}
	}
	return false
}

type shellRead struct {
	path   string
	offset uint64
	limit  uint64
}

func unquoteShell(value string) string {
	if len(value) >= 2 && value[0] == '\'' && value[len(value)-1] == '\'' {
		return value[1 : len(value)-1]
	}
	if len(value) >= 2 && value[0] == '"' && value[len(value)-1] == '"' {
		return value[1 : len(value)-1]
	}
	return value
}

func sedWritesInPlace(token string) bool {
	return token == "--in-place" || strings.HasPrefix(token, "--in-place=") ||
		(strings.HasPrefix(token, "-") && !strings.HasPrefix(token, "--") &&
			strings.Contains(token[1:], "i"))
}

func sedRange(value string) (uint64, uint64, bool) {
	value = strings.TrimSuffix(value, "p")
	startText, endText, found := strings.Cut(value, ",")
	if !found {
		line, ok := parseUintText(value)
		if !ok || line == 0 {
			return 0, 0, false
		}
		return line, line, true
	}
	if endText == "$" {
		return 0, 0, false
	}
	start, okStart := parseUintText(startText)
	end, okEnd := parseUintText(endText)
	if !okStart || !okEnd || start == 0 || end < start {
		return 0, 0, false
	}
	return start, end, true
}

func joinShellPath(prefix, path string) string {
	if strings.HasPrefix(path, "/") || prefix == "" {
		return path
	}
	return prefix + "/" + path
}

func changePrefix(prefix *string, target string) {
	switch {
	case target == "" || target == ".":
		*prefix = ""
	case strings.HasPrefix(target, "/") || *prefix == "":
		*prefix = target
	default:
		*prefix = *prefix + "/" + target
	}
}

func catRead(tokens []string, prefix string) (shellRead, bool) {
	var paths []string
	for _, token := range tokens[1:] {
		if !strings.HasPrefix(token, "-") {
			paths = append(paths, unquoteShell(token))
		}
	}
	if len(paths) != 1 || paths[0] == "" || paths[0] == "-" {
		return shellRead{}, false
	}
	return shellRead{joinShellPath(prefix, paths[0]), 1, 2000}, true
}

func sedRead(tokens []string, prefix string) (shellRead, bool) {
	for _, token := range tokens {
		if sedWritesInPlace(token) {
			return shellRead{}, false
		}
	}
	hasN := false
	for _, token := range tokens {
		if strings.HasPrefix(token, "-n") {
			hasN = true
			break
		}
	}
	if !hasN {
		return shellRead{}, false
	}
	var haveRange bool
	var start, end uint64
	var paths []string
	for _, token := range tokens[1:] {
		token = unquoteShell(token)
		if strings.HasPrefix(token, "-") {
			continue
		}
		if !haveRange {
			if parsedStart, parsedEnd, ok := sedRange(token); ok {
				start, end = parsedStart, parsedEnd
				haveRange = true
				continue
			}
		}
		paths = append(paths, token)
	}
	if !haveRange || len(paths) != 1 || paths[0] == "" {
		return shellRead{}, false
	}
	span := uint64(0)
	if end >= start {
		span = end - start
	}
	span = min(span+1, 2000)
	return shellRead{joinShellPath(prefix, paths[0]), start, span}, true
}

func simpleShellReads(command string) ([]shellRead, bool) {
	if command == "" || strings.ContainsAny(command, "|><`\n") || strings.Contains(command, "$(") {
		return nil, false
	}
	var reads []shellRead
	prefix := ""
	for _, part := range strings.Split(command, "&&") {
		for _, raw := range strings.Split(part, ";") {
			segment := strings.TrimSpace(raw)
			if segment == "" {
				continue
			}
			tokens := strings.Fields(segment)
			if len(tokens) == 0 {
				return nil, false
			}
			program := unquoteShell(tokens[0])
			switch program {
			case "cd":
				target := ""
				if len(tokens) > 1 {
					target = unquoteShell(tokens[1])
				}
				changePrefix(&prefix, target)
			case "echo":
			case "cat":
				read, ok := catRead(tokens, prefix)
				if !ok {
					return nil, false
				}
				reads = append(reads, read)
			case "sed":
				read, ok := sedRead(tokens, prefix)
				if !ok {
					return nil, false
				}
				reads = append(reads, read)
			default:
				return nil, false
			}
		}
	}
	if len(reads) == 0 {
		return nil, false
	}
	return reads, true
}

func readBatchOperation(ctx context.Context, environment sandbox.Environment, requests []sandbox.ReadRequest) ([]sandbox.ReadBatchEntry, error) {
	output, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpReadBatch, Requests: requests})
	if err != nil {
		return nil, err
	}
	if output.ExitCode != 0 {
		return nil, failed(fmt.Sprintf("batch read exited with code %d", output.ExitCode))
	}
	var entries []sandbox.ReadBatchEntry
	if err := json.Unmarshal(jsontext.Value(output.Stdout), &entries); err != nil {
		return nil, failed("invalid batch read result: " + err.Error())
	}
	return entries, nil
}

func readableShellPaths(ctx context.Context, environment sandbox.Environment, reads []shellRead) bool {
	requests := make([]sandbox.ReadRequest, 0, len(reads))
	for _, read := range reads {
		one, two := 1, 1
		requests = append(requests, sandbox.ReadRequest{Path: read.path, Offset: &one, Limit: &two})
	}
	entries, err := readBatchOperation(ctx, environment, requests)
	if err != nil {
		return false
	}
	if len(entries) != len(reads) {
		return false
	}
	for _, entry := range entries {
		if entry.Error != "" {
			return false
		}
	}
	return true
}

func shellReadNotice(reads []shellRead) string {
	var message strings.Builder
	message.WriteString("shell read output was truncated, so no edit receipts were recorded. Complete simple shell reads can record receipts, but this output cannot authorize edits. Call the `read` tool with each JSON argument object below; preserve offset and limit to read the requested ranges rather than the start of the file:\n")
	for _, read := range reads {
		arguments := map[string]any{"path": read.path, "offset": read.offset, "limit": read.limit}
		message.WriteString("  " + marshalJSON(arguments) + "\n")
	}
	return message.String()
}

func receiptKey(environment sandbox.Environment, path string) string {
	workspace := environment.Workspace()
	if workspace == "" {
		return path
	}
	if !strings.HasPrefix(path, "/") {
		return path
	}
	cleanWorkspace := strings.TrimSuffix(workspace, "/")
	if path == cleanWorkspace {
		return ""
	}
	if prefix := cleanWorkspace + "/"; strings.HasPrefix(path, prefix) {
		return strings.TrimPrefix(path, prefix)
	}
	return path
}

func recordShellReadReceipts(ctx context.Context, environment sandbox.Environment, box *receiptsBox, reads []shellRead) []string {
	var notes []string
	requests := make([]sandbox.ReadRequest, 0, len(reads))
	for _, read := range reads {
		if read.offset > math.MaxInt || read.limit > math.MaxInt {
			return nil
		}
		offset, limit := int(read.offset), int(read.limit)
		requests = append(requests, sandbox.ReadRequest{Path: read.path, Offset: &offset, Limit: &limit})
	}
	entries, err := readBatchOperation(ctx, environment, requests)
	if err != nil {
		return notes
	}
	for index, read := range reads {
		if index >= len(entries) {
			break
		}
		entry := entries[index]
		if entry.Error != "" || entry.Version == "" || entry.Start == nil || entry.End == nil {
			continue
		}
		receipt, ok := parseReadReceipt(fmt.Sprintf("Version: %s\nRead-Range: %d-%d\n", entry.Version, *entry.Start, *entry.End))
		if !ok {
			continue
		}
		key := receiptKey(environment, read.path)
		box.mu.Lock()
		event := box.book.beginRead(key)
		box.book.recordRead(key, receipt, event)
		box.mu.Unlock()
		notes = append(notes, fmt.Sprintf("note: recorded edit receipt for %s Read-Range: %d-%d\n", rustQuote(read.path), receipt.Start, receipt.End))
	}
	return notes
}

func failureEvidence(stdout, stderr string) (string, bool) {
	markers := []string{"error", "failed", "panic", "fatal", "denied"}
	marker := func(text string) (string, bool) {
		for _, line := range rustLines(text) {
			trimmed := strings.TrimSpace(line)
			if trimmed == "" {
				continue
			}
			lower := asciiLower(trimmed)
			for _, candidate := range markers {
				if strings.Contains(lower, candidate) {
					return trimmed, true
				}
			}
		}
		return "", false
	}
	last := func(text string) (string, bool) {
		lines := rustLines(text)
		for index := len(lines) - 1; index >= 0; index-- {
			trimmed := strings.TrimSpace(lines[index])
			if trimmed != "" {
				return trimmed, true
			}
		}
		return "", false
	}
	var line string
	var ok bool
	if line, ok = marker(stderr); !ok {
		if line, ok = marker(stdout); !ok {
			if line, ok = last(stderr); !ok {
				if line, ok = last(stdout); !ok {
					return "", false
				}
			}
		}
	}
	if utf8.RuneCountInString(line) > 160 {
		runes := []rune(line)
		line = string(runes[:159]) + "…"
	}
	return line, true
}

func hasPipeline(command string) bool {
	for _, part := range strings.Split(command, "||") {
		if strings.Contains(part, "|") {
			return true
		}
	}
	return false
}

func pushShellStatus(rendered *strings.Builder, command string, status shellStatus, exitCode int, stdout, stderr string) {
	fmt.Fprintf(rendered, "status: %s\n", status.label())
	switch status {
	case shellNoMatch:
		rendered.WriteString("note: no matches; exit status 1 is a normal search result\n")
	case shellSigPipe:
		rendered.WriteString("note: a pipeline reader exited early; output may be truncated\n")
	case shellFailed:
		if evidence, ok := failureEvidence(stdout, stderr); ok {
			fmt.Fprintf(rendered, "failure: exit %d · %s\n", exitCode, evidence)
		}
		if hasPipeline(command) {
			rendered.WriteString("note: a pipeline determines this status; with pipefail, the rightmost failing stage decides\n")
		} else if strings.ContainsAny(command, ";") || strings.Contains(command, "&&") || strings.Contains(command, "||") {
			rendered.WriteString("note: a compound shell's final or short-circuited command determined this status\n")
		}
	}
}

type receipt struct {
	Version string
	Start   uint64
	End     uint64
}

const maxReceiptsPerPath = 16

type receiptBook struct {
	ExplicitEditsOnly bool
	Receipts          map[string][]receipt
	Events            map[string]uint64
	NextEvent         uint64
}

type receiptsBox struct {
	mu   sync.Mutex
	book receiptBook
}

func newReceiptBook() receiptBook {
	return receiptBook{Receipts: map[string][]receipt{}, Events: map[string]uint64{}}
}

func (b *receiptBook) beginRead(path string) uint64 {
	if event, ok := b.Events[path]; ok {
		return event
	}
	b.Events[path] = 0
	return 0
}

func (b *receiptBook) beginMutation(path string) ([]receipt, uint64) {
	b.NextEvent++
	event := b.NextEvent
	if b.Events == nil {
		b.Events = map[string]uint64{}
	}
	if b.Receipts == nil {
		b.Receipts = map[string][]receipt{}
	}
	b.Events[path] = event
	taken := b.Receipts[path]
	delete(b.Receipts, path)
	if taken == nil {
		taken = []receipt{}
	}
	return taken, event
}

func saturatingAddOne(value uint64) uint64 {
	if value == ^uint64(0) {
		return value
	}
	return value + 1
}

func (b *receiptBook) recordRead(path string, value receipt, event uint64) {
	recorded := uint64(0)
	if current, ok := b.Events[path]; ok {
		recorded = current
	}
	if recorded != event {
		return
	}
	if b.Receipts == nil {
		b.Receipts = map[string][]receipt{}
	}
	if b.Events == nil {
		b.Events = map[string]uint64{}
	}
	if _, present := b.Receipts[path]; !present && len(b.Receipts) >= 128 {
		clear(b.Receipts)
		clear(b.Events)
		b.Events[path] = event
	}
	entry := b.Receipts[path]
	if len(entry) > 0 && entry[0].Version != value.Version {
		entry = nil
	}
	entry = append(entry, value)
	slices.SortStableFunc(entry, func(a, c receipt) int {
		switch {
		case a.Start < c.Start:
			return -1
		case a.Start > c.Start:
			return 1
		}
		return 0
	})
	var merged []receipt
	for _, item := range entry {
		if len(merged) > 0 {
			existing := &merged[len(merged)-1]
			if item.Start <= saturatingAddOne(existing.End) && existing.Start <= saturatingAddOne(item.End) {
				existing.Start = min(existing.Start, item.Start)
				existing.End = max(existing.End, item.End)
				continue
			}
		}
		merged = append(merged, item)
	}
	if len(merged) > maxReceiptsPerPath {
		merged = merged[len(merged)-maxReceiptsPerPath:]
	}
	b.Receipts[path] = merged
}

func (b *receiptBook) restore(path string, values []receipt, event uint64) {
	current, ok := b.Events[path]
	if !ok || current != event {
		return
	}
	if _, present := b.Receipts[path]; present {
		return
	}
	if len(b.Receipts) >= 128 {
		clear(b.Receipts)
		clear(b.Events)
		b.Events[path] = event
	}
	copied := make([]receipt, len(values))
	copy(copied, values)
	b.Receipts[path] = copied
}

func (b *receiptBook) reset() {
	clear(b.Receipts)
	clear(b.Events)
	b.NextEvent = 0
}

func parseReadReceipt(stdout string) (receipt, bool) {
	lines := rustLines(stdout)
	if len(lines) < 2 {
		return receipt{}, false
	}
	version, ok := strings.CutPrefix(lines[0], "Version: ")
	if !ok {
		return receipt{}, false
	}
	rangeLine, ok := strings.CutPrefix(lines[1], "Read-Range: ")
	if !ok {
		return receipt{}, false
	}
	startText, endText, found := strings.Cut(rangeLine, "-")
	if !found {
		return receipt{}, false
	}
	start, okStart := parseUintText(startText)
	end, okEnd := parseUintText(endText)
	if !okStart || !okEnd {
		return receipt{}, false
	}
	empty := start == 1 && end == 0
	if len(version) != 64 || !isHex(version) || start == 0 || end < start && !empty {
		return receipt{}, false
	}
	return receipt{version, start, end}, true
}

func isHex(text string) bool {
	for _, b := range []byte(text) {
		digit := b >= '0' && b <= '9' || b >= 'a' && b <= 'f' || b >= 'A' && b <= 'F'
		if !digit {
			return false
		}
	}
	return true
}

func missingReceiptError(path, reason string) error {
	return denied(fmt.Sprintf("read receipt missing for %s: %s. Use the `read` tool for %s with an offset and limit whose returned Read-Range covers every line of old_text, then retry. The required read range must include the entire edit (a verified empty file reports Read-Range: 1-0 and requires empty old_text).", rustQuote(path), reason, rustQuote(path)))
}

func internalReadReceipt(ctx context.Context, environment sandbox.Environment, path string) (receipt, error) {
	output, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpRead, Path: path, Offset: 1, Limit: 2000})
	if err != nil {
		if isCancelledError(err) {
			return receipt{}, sandbox.ErrCancelled
		}
		return receipt{}, missingReceiptError(path, "automatic read failed: "+err.Error())
	}
	if output.ExitCode != 0 {
		return receipt{}, missingReceiptError(path, fmt.Sprintf("automatic read exited with code %d", output.ExitCode))
	}
	if strings.HasPrefix(output.Stdout, "Document-Format: ") {
		return receipt{}, denied("extracted documents do not authorize verified edits; use an explicitly authorized whole-file write")
	}
	value, ok := parseReadReceipt(output.Stdout)
	if !ok {
		return receipt{}, missingReceiptError(path, "automatic read returned invalid Version/Read-Range headers")
	}
	if output.Truncated {
		next := saturatingAddOne(value.End)
		return receipt{}, missingReceiptError(path, fmt.Sprintf("automatic read was truncated at Read-Range: %d-%d; a truncated automatic read cannot authorize an edit. Read the exact old_text range with `read`, or continue from offset %d with limit 2000 and repeat until the returned range covers old_text, then retry the edit", value.Start, value.End, next))
	}
	return value, nil
}

func isCancelledError(err error) bool {
	if err == nil {
		return false
	}
	type iser interface{ Is(error) bool }
	if candidate, ok := err.(iser); ok && candidate.Is(sandbox.ErrCancelled) {
		return true
	}
	return err == sandbox.ErrCancelled || err.Error() == sandbox.ErrCancelled.Error()
}

func restoreEditReceipt(box *receiptsBox, path string, values []receipt, explicit bool, event uint64) {
	if !explicit || len(values) == 0 {
		return
	}
	box.mu.Lock()
	box.book.restore(path, values, event)
	box.mu.Unlock()
}

func editFailure(path string, values []receipt, err error) error {
	execution, ok := err.(*sandbox.Error)
	if !ok {
		return err
	}
	if execution.Kind != sandbox.KindDenied && execution.Kind != sandbox.KindFailed {
		return err
	}
	failedMode := execution.Kind == sandbox.KindFailed
	core := strings.TrimPrefix(execution.Message, "execution denied: ")
	if core == execution.Message {
		core = strings.TrimPrefix(execution.Message, "execution failed: ")
	}
	rangeText := "the last read range"
	if len(values) == 1 {
		rangeText = fmt.Sprintf("Read-Range: %d-%d", values[0].Start, values[0].End)
	} else if len(values) > 1 {
		parts := make([]string, 0, len(values))
		for _, value := range values {
			parts = append(parts, fmt.Sprintf("%d-%d", value.Start, value.End))
		}
		rangeText = "Read-Ranges: " + strings.Join(parts, ", ")
	}
	hint := ""
	if rest, found := strings.CutPrefix(core, "edit text was not found\n"); found {
		core = "edit text was not found"
		hint = rest
	}
	var detail string
	switch {
	case core == "edit text was not found":
		detail = fmt.Sprintf("edit text was not found in %s: the file version is unchanged, but old_text did not match the last read range (%s). Retry with old_text inside one of those ranges or read %s again.", rustQuote(path), rangeText, rustQuote(path))
		if hint != "" {
			detail += "\n" + hint
		}
	case core == "edit match must occur exactly once":
		detail = fmt.Sprintf("edit match must occur exactly once in %s within %s; add surrounding context or read %s again.", rustQuote(path), rangeText, rustQuote(path))
	case core == "edit is outside the last authorized read range":
		detail = fmt.Sprintf("edit is outside the last authorized read range in %s (%s); read the affected range of %s again.", rustQuote(path), rangeText, rustQuote(path))
	case core == "file version changed; reread before editing":
		detail = fmt.Sprintf("file version changed for %s; read %s again before editing.", rustQuote(path), rustQuote(path))
	case strings.HasPrefix(core, "edit "):
		detail = core
	default:
		return err
	}
	if failedMode {
		return failed(detail)
	}
	return denied(detail)
}

func singleEditPair(hasOld, hasNew bool) error {
	switch {
	case hasOld && hasNew:
		return nil
	case hasOld:
		return denied("edit is missing new_text; provide both old_text and new_text")
	case hasNew:
		return denied("edit is missing old_text; provide both old_text and new_text")
	}
	return denied("edit requires either old_text and new_text, or a non-empty edits array")
}

func validateEditEntry(index int, raw jsontext.Value) error {
	edit, ok := jsonParseObject(raw)
	if !ok {
		return denied(fmt.Sprintf("edits[%d] must be an object with old_text and new_text", index))
	}
	for _, key := range mapKeysSorted(edit) {
		if key != "old_text" && key != "new_text" {
			return denied(fmt.Sprintf("edits[%d] has an unknown field; only old_text and new_text are allowed", index))
		}
	}
	for _, field := range []string{"old_text", "new_text"} {
		value, ok := edit[field]
		if !ok {
			return denied(fmt.Sprintf("edits[%d] is missing string field %s", index, field))
		}
		if _, ok := jsonAsString(value); !ok {
			return denied(fmt.Sprintf("edits[%d] is missing string field %s", index, field))
		}
	}
	return nil
}

func validateEditArguments(m jmap) (bool, error) {
	for _, key := range mapKeysSorted(m) {
		if key != "path" && key != "old_text" && key != "new_text" && key != "edits" {
			return false, unknownArgument("edit")
		}
	}
	_, hasOld := m["old_text"]
	_, hasNew := m["new_text"]
	value, hasEdits := m["edits"]
	if !hasEdits {
		return false, singleEditPair(hasOld, hasNew)
	}
	if hasOld || hasNew {
		return false, denied("edit accepts either old_text/new_text or edits[], not both")
	}
	edits, ok := jsonParseArray(value)
	if !ok {
		return false, denied("edits must be an array of {old_text,new_text} objects")
	}
	if len(edits) == 0 {
		return false, denied("edits must not be empty")
	}
	for index, edit := range edits {
		if err := validateEditEntry(index, edit); err != nil {
			return false, err
		}
	}
	return true, nil
}

func applyDefaults(name string, m jmap) {
	put := func(key string, value jsontext.Value) {
		if _, ok := m[key]; !ok {
			m[key] = value
		}
	}
	switch name {
	case "read":
		put("offset", jsonNumberValue(1))
		put("limit", jsonNumberValue(readLineCap))
	case "ast_search":
		put("limit", jsonNumberValue(100))
	case "search":
		put("kind", jsonStringValue("text"))
		put("limit", jsonNumberValue(100))
		put("include", jsonArrayValue(nil))
		put("exclude", jsonArrayValue(nil))
		put("regex", jsonBoolValue(false))
		put("case_insensitive", jsonBoolValue(false))
		put("context", jsonNumberValue(0))
		put("files_only", jsonBoolValue(false))
	}
}

func takeReduceOutput(m jmap) (bool, error) {
	value, ok := m["reduce_output"]
	if !ok {
		return true, nil
	}
	delete(m, "reduce_output")
	flag, ok := jsonAsBool(value)
	if !ok {
		return false, denied("reduce_output must be boolean")
	}
	return flag, nil
}

func optionalText(m jmap, key string) (string, bool, error) {
	value, ok := m[key]
	if !ok {
		return "", false, nil
	}
	text, ok := jsonAsString(value)
	if !ok {
		return "", false, denied(fmt.Sprintf("inspect argument %s must be a string", rustQuote(key)))
	}
	return text, true, nil
}

var inspectOperations = []string{
	"uname", "whoami", "id", "os_release", "disk_usage", "memory", "uptime",
	"processes", "list_dir", "systemctl_status",
}

const inspectOutputLimit = 32_768

func inspectOperationList() string {
	quoted := make([]string, 0, len(inspectOperations))
	for _, name := range inspectOperations {
		quoted = append(quoted, rustQuote(name))
	}
	return strings.Join(quoted, ", ")
}

func parseInspection(arguments jsontext.Value) (string, policy.Inspection, error) {
	m, ok := jsonParseObject(arguments)
	if !ok {
		return "", policy.Inspection{}, denied("inspect arguments must be an object with an \"operation\" field")
	}
	expected := inspectOperationList()
	for _, key := range mapKeysSorted(m) {
		if key != "operation" && key != "path" && key != "unit" {
			return "", policy.Inspection{}, denied(fmt.Sprintf("inspect does not accept argument %s; expected only \"operation\", optional \"path\" for list_dir, and optional \"unit\" for systemctl_status", rustQuote(key)))
		}
	}
	nameValue, ok := m["operation"]
	if !ok {
		return "", policy.Inspection{}, denied(fmt.Sprintf("inspect is missing required argument \"operation\"; expected one of: %s", expected))
	}
	name, ok := jsonAsString(nameValue)
	if !ok {
		return "", policy.Inspection{}, denied(fmt.Sprintf("inspect argument \"operation\" must be a string; expected one of: %s", expected))
	}
	path, hasPath, err := optionalText(m, "path")
	if err != nil {
		return "", policy.Inspection{}, err
	}
	unit, hasUnit, err := optionalText(m, "unit")
	if err != nil {
		return "", policy.Inspection{}, err
	}
	if !slices.Contains(inspectOperations, name) {
		return "", policy.Inspection{}, denied(fmt.Sprintf("inspect operation %s is not supported; expected one of: %s", rustQuote(name), expected))
	}
	if name != "list_dir" && hasPath {
		return "", policy.Inspection{}, denied(fmt.Sprintf("inspect operation %s does not accept \"path\"; only list_dir accepts \"path\"", rustQuote(name)))
	}
	if name != "systemctl_status" && hasUnit {
		return "", policy.Inspection{}, denied(fmt.Sprintf("inspect operation %s does not accept \"unit\"; only systemctl_status accepts \"unit\"", rustQuote(name)))
	}
	command := policy.Inspection{Kind: name}
	if name == "whoami" {
		command.Kind = "who_am_i"
	}
	switch name {
	case "list_dir":
		if !hasPath {
			return "", policy.Inspection{}, denied("inspect operation \"list_dir\" requires argument \"path\"; expected an absolute path under one of: " + strings.Join(policy.ListDirRoots, ", "))
		}
		if err := policy.ValidateListDirPath(path); err != nil {
			return "", policy.Inspection{}, denied(fmt.Sprintf("inspect argument \"path\" is not allowed for list_dir: %s", err))
		}
		command.Path = path
	case "systemctl_status":
		if !hasUnit {
			return "", policy.Inspection{}, denied("inspect operation \"systemctl_status\" requires argument \"unit\"; expected a unit name such as \"nginx.service\"")
		}
		if err := policy.ValidateSystemctlUnit(unit); err != nil {
			return "", policy.Inspection{}, denied(fmt.Sprintf("inspect argument \"unit\" is not allowed for systemctl_status: %s", err))
		}
		command.Unit = unit
	}
	return name, command, nil
}

// ToolDefinition construction.
type schemaMap map[string]any

func stripDescriptions(value any) {
	switch v := value.(type) {
	case map[string]any:
		delete(v, "description")
		for _, item := range v {
			stripDescriptions(item)
		}
	case schemaMap:
		delete(v, "description")
		for _, item := range v {
			stripDescriptions(item)
		}
	case []any:
		for _, item := range v {
			stripDescriptions(item)
		}
	case []string:
	}
}

func toolDefinition(name string) models.ToolDefinition {
	var description string
	var properties map[string]any
	var required []string
	switch name {
	case "read":
		description = "Read UTF-8, PDF/DOCX/spreadsheets or directories. Supply either path (with optional offset/limit) or files[] (up to 16), not both. UTF-8 reads issue versioned edit receipts."
		properties = map[string]any{
			"path":   map[string]any{"type": "string"},
			"offset": map[string]any{"type": "integer", "minimum": 1},
			"limit":  map[string]any{"type": "integer", "minimum": 1, "default": readLineCap},
			"files": map[string]any{
				"type": "array", "minItems": 1, "maxItems": maxReadFiles,
				"items": map[string]any{
					"type": "object",
					"properties": map[string]any{
						"path":   map[string]any{"type": "string"},
						"offset": map[string]any{"type": "integer", "minimum": 1},
						"limit":  map[string]any{"type": "integer", "minimum": 1},
					},
					"required": []string{"path"},
				},
			},
		}
	case "ast_search":
		description = "Read-only parser-backed AST pattern search through host-installed ast-grep. Optional: enable in trusted tool configuration. Never loads project parser configuration. Ranges are zero-based."
		properties = map[string]any{
			"path":     map[string]any{"type": "string"},
			"pattern":  map[string]any{"type": "string", "maxLength": 4096},
			"language": map[string]any{"type": "string", "enum": []string{"rust", "python", "javascript", "typescript", "go", "json"}},
			"limit":    map[string]any{"type": "integer", "minimum": 1, "maximum": 200},
		}
		required = []string{"path", "pattern", "language"}
	case "search":
		description = "Search: query/queries[] (16), files/text/declarations, globs, regex, case, context, files_only; reports outcome."
		properties = map[string]any{
			"path":             map[string]any{"type": "string"},
			"query":            map[string]any{"type": "string", "maxLength": 1024},
			"queries":          map[string]any{"type": "array", "minItems": 1, "maxItems": 16, "items": map[string]any{"type": "string", "maxLength": 1024}},
			"kind":             map[string]any{"type": "string", "enum": []string{"files", "text", "declarations"}},
			"limit":            map[string]any{"type": "integer", "minimum": 1},
			"include":          map[string]any{"type": "array", "maxItems": 64, "items": map[string]any{"type": "string"}},
			"exclude":          map[string]any{"type": "array", "maxItems": 64, "items": map[string]any{"type": "string"}},
			"regex":            map[string]any{"type": "boolean"},
			"case_insensitive": map[string]any{"type": "boolean"},
			"context":          map[string]any{"type": "integer", "minimum": 0, "maximum": 20},
			"files_only":       map[string]any{"type": "boolean"},
		}
		required = []string{"path"}
	case "write":
		description = "Create/replace UTF-8; parent must exist."
		properties = map[string]any{
			"path":    map[string]any{"type": "string"},
			"content": map[string]any{"type": "string"},
		}
		required = []string{"path", "content"}
	case "edit":
		description = "Exact edits: path + edits[{oldText,newText}], or files[] (16 files/64 hunks maximum). Read complete matches first: exact version, unique matches, no overlaps. Attempts consume read ranges. Displayed changed lines authorize follow-up edits. Batch preflight precedes ordered, not atomic, writes."
		properties = map[string]any{
			"path": map[string]any{"type": "string"},
			"edits": map[string]any{
				"type": "array", "minItems": 1,
				"items": map[string]any{
					"type": "object",
					"properties": map[string]any{
						"oldText": map[string]any{"type": "string", "description": "Exact unique text. Empty only with Read-Range: 1-0."},
						"newText": map[string]any{"type": "string"},
					},
					"required": []string{"oldText", "newText"},
				},
			},
		}
	default:
		name = "bash"
		description = "Run commands (300000 ms default). timeout seconds OR timeout_ms. Long work: jobs. Background children die on return. Foreground output has a private raw capture; read it, not log wrappers."
		properties = map[string]any{
			"command":       map[string]any{"type": "string"},
			"timeout":       map[string]any{"type": "integer", "minimum": 1, "maximum": sandbox.MaxShellTimeoutMS / 1000},
			"timeout_ms":    map[string]any{"type": "integer", "minimum": 1, "maximum": sandbox.MaxShellTimeoutMS, "default": sandbox.DefaultShellTimeoutMS},
			"reduce_output": map[string]any{"type": "boolean", "default": true, "description": "False keeps raw output."},
		}
		required = []string{"command"}
	}
	if name == "edit" {
		nested := deepCopyMap(properties)
		stripDescriptions(nested)
		entry := map[string]any{
			"type": "object", "properties": nested, "required": []string{"path"},
		}
		properties["files"] = map[string]any{
			"type": "array", "minItems": 1, "maxItems": 16, "items": entry,
		}
	}
	// Provider tool schemas must be plain objects at the root: Anthropic and
	// some Chat Completions routes reject root anyOf/oneOf/allOf. read's
	// path-or-files constraint is documented above and enforced at execution.
	parameters := map[string]any{"type": "object", "properties": properties}
	if len(required) > 0 {
		parameters["required"] = required
	}
	return models.ToolDefinition{Name: name, Description: description, Parameters: jsontext.Value(marshalJSON(parameters))}
}

func deepCopyValue(value any) any {
	switch v := value.(type) {
	case map[string]any:
		return deepCopyMap(v)
	case []any:
		out := make([]any, len(v))
		for i, item := range v {
			out[i] = deepCopyValue(item)
		}
		return out
	case []string:
		copied := make([]string, len(v))
		copy(copied, v)
		return copied
	}
	return value
}

func deepCopyMap(value map[string]any) map[string]any {
	out := make(map[string]any, len(value))
	for key, item := range value {
		out[key] = deepCopyValue(item)
	}
	return out
}

// definitions holds one models.ToolDefinition for each built-in name.
var definitions sync.Map

// Builtin is one of the built-in tools. All built-ins share its receipts.
type Builtin struct {
	name              string
	receipts          *receiptsBox
	legacyWriteOutput bool
}

// Builtins returns the core tools in their fixed order.
func Builtins() []agent.Tool {
	shared := &receiptsBox{book: newReceiptBook()}
	names := []string{"read", "write", "edit", "bash", "search", "ast_search"}
	out := make([]agent.Tool, 0, len(names))
	for _, name := range names {
		out = append(out, &Builtin{name: name, receipts: shared})
	}
	return out
}

func (b *Builtin) Name() string { return b.name }

func (b *Builtin) Definition() models.ToolDefinition {
	// Each request asks for each definition, so the schema is built once.
	cached, ok := definitions.Load(b.name)
	if !ok {
		cached, _ = definitions.LoadOrStore(b.name, toolDefinition(b.name))
	}
	definition := cached.(models.ToolDefinition)
	definition.Parameters = definition.Parameters.Clone()
	return definition
}
func (b *Builtin) ResetSession() {
	b.receipts.mu.Lock()
	b.receipts.book.reset()
	b.receipts.mu.Unlock()
}
func (b *Builtin) ReadOnly() bool {
	return b.name == "read" || b.name == "search" || b.name == "ast_search"
}
func (b *Builtin) ParallelSafe() bool { return b.name == "read" || b.name == "search" }
func (b *Builtin) EarlyStart() bool   { return b.name == "search" }
func (b *Builtin) PromptSnippet() string {
	switch b.name {
	case "read":
		return "Read text, documents, or directories; only UTF-8 source reads issue edit receipts."
	case "write":
		return "Create or fully replace a UTF-8 file."
	case "edit":
		return "Edit path + edits[{oldText,newText}] or files[] for a preflighted batch. Attempts consume read ranges. Inspect changed lines; reread omitted/stale ranges. Empty oldText: Read-Range: 1-0."
	case "bash":
		return "Run shell searches, builds, and tests; use jobs for long commands and read for file contents."
	case "search":
		return "Prefer native search for files, text, regexes, or declarations. No rg dependency."
	case "ast_search":
		return "Parser-backed AST pattern search through installed ast-grep."
	}
	return ""
}

func (b *Builtin) Execute(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error) {
	return b.executeArguments(ctx, arguments, environment)
}

func (b *Builtin) executeArguments(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error) {
	m, err := prepareArguments(b.name, arguments)
	if err != nil {
		return "", err
	}
	return b.executeMap(ctx, m, environment)
}

func (b *Builtin) executeMap(ctx context.Context, m jmap, environment sandbox.Environment) (string, error) {
	if _, hasFiles := m["files"]; hasFiles && (b.name == "edit" || b.name == "read") {
		return b.executeBatch(ctx, m, environment)
	}
	if _, hasOperation := m["operation"]; hasOperation {
		return "", denied("operation is not a tool argument")
	}
	path := ""
	if value, ok := m["path"]; ok {
		if text, ok := jsonAsString(value); ok {
			path = text
		}
	}
	receiptPath := receiptKey(environment, path)
	var edit editState
	var readEvent uint64
	var err error
	if b.name == "edit" {
		edit, err = b.beginEdit(ctx, m, environment, path, receiptPath)
		if err != nil {
			return "", err
		}
	} else {
		readEvent = b.beginPlainReceipt(receiptPath)
	}
	applyDefaults(b.name, m)
	reductionProfile, shellCommand, err := b.shellRequest(m)
	if err != nil {
		edit.restore(b.receipts, receiptPath)
		return "", err
	}
	operation, err := parseOperation(b.name, m, edit)
	if err != nil {
		edit.restore(b.receipts, receiptPath)
		return "", err
	}
	if operation.Kind == sandbox.OpShell {
		if err := validateShellRequest(operation.Command, operation.TimeoutMS); err != nil {
			edit.restore(b.receipts, receiptPath)
			return "", err
		}
	}
	var shellReads []shellRead
	if operation.Kind == sandbox.OpShell {
		if reads, ok := simpleShellReads(operation.Command); ok &&
			readableShellPaths(ctx, environment, reads) {
			shellReads = reads
		}
	}
	operation = classifyInspection(operation)
	output, err := environment.Execute(ctx, operation)
	if err != nil {
		edit.restore(b.receipts, receiptPath)
		if b.name == "read" {
			err = captureUnavailableError(path, err)
		}
		return "", b.failureError(path, &edit, err)
	}
	if output.ExitCode == 0 {
		if err := b.recordSuccess(receiptPath, &edit, output.Stdout, readEvent); err != nil {
			return "", err
		}
	}
	if b.name == "write" && output.ExitCode == 0 && !b.legacyWriteOutput {
		lines := strings.Count(operation.Content, "\n")
		if operation.Content != "" && !strings.HasSuffix(operation.Content, "\n") {
			lines++
		}
		output.Stdout += fmt.Sprintf("\nWritten: %q\nLines: %d\nBytes: %d", operation.Path, lines, len(operation.Content))
	}
	var captureWarning string
	var capture *Capture
	if shellCommand != nil {
		value, captureErr := captureAndReduce(reductionProfile, &output, environment.CaptureDirectory)
		if captureErr != nil {
			captureWarning = "Private raw capture unavailable; output was not changed: " + captureErr.Error()
		} else {
			capture = &value
		}
	}
	var presentation *capturePresentation
	if capture != nil {
		presentation = &capturePresentation{capture: capture}
	} else if captureWarning != "" {
		presentation = &capturePresentation{warning: captureWarning}
	}
	rendered, err := b.renderResult(ctx, &output, shellCommand, shellReads, presentation, environment)
	if err != nil {
		edit.restore(b.receipts, receiptPath)
		return "", err
	}
	if rendered.failed {
		edit.restore(b.receipts, receiptPath)
		return "", failed(rendered.text)
	}
	if b.name == "search" || b.name == "ast_search" {
		return output.Stdout, nil
	}
	return rendered.text, nil
}

func captureUnavailableError(path string, err error) error {
	for _, part := range strings.FieldsFunc(path, func(r rune) bool { return r == '/' || r == '\\' }) {
		if strings.HasPrefix(part, "spore-reduced-") || strings.HasPrefix(part, "spore-output-") {
			if execution, ok := err.(*sandbox.Error); ok && execution.Kind == sandbox.KindIO &&
				strings.Contains(execution.Message, "No such file or directory") {
				return failed(fmt.Sprintf("Private raw capture is unavailable or expired: %s. The command was not rerun.", path))
			}
		}
	}
	return err
}

func (b *Builtin) executeBatch(ctx context.Context, m jmap, environment sandbox.Environment) (string, error) {
	if b.name == "edit" {
		return b.executeFiles(ctx, m, environment)
	}
	return b.executeReadFiles(ctx, m, environment)
}

func (b *Builtin) executeFiles(ctx context.Context, m jmap, environment sandbox.Environment) (string, error) {
	files, err := validateEditFiles(m, environment)
	if err != nil {
		return "", err
	}
	states, operations, err := b.prepareEdits(ctx, files, environment)
	if err != nil {
		return "", err
	}
	output, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpVerifiedEditFiles, Files: operations})
	if err != nil {
		if execution, ok := err.(*sandbox.Error); ok &&
			(execution.Kind == sandbox.KindDenied || execution.Kind == sandbox.KindCancelled) {
			b.restoreEdits(states)
			return "", err
		}
		if isCancelledError(err) {
			b.restoreEdits(states)
			return "", sandbox.ErrCancelled
		}
		return "", failed(fmt.Sprintf("Batch interrupted: %s. Application state is unknown. Reread all affected paths before retrying.", err))
	}
	b.recordEditSections(states, output)
	rendered := renderOutput(nil, -1, false, nil, output, output.Truncated || len(output.Stdout) > structuredStdoutLimit, nil)
	if output.ExitCode != 0 {
		return "", failed(rendered)
	}
	return rendered, nil
}

func (b *Builtin) restoreEdits(states []editStateEntry) {
	for _, state := range states {
		state.state.restore(b.receipts, state.key)
	}
}

type editStateEntry struct {
	key   string
	state editState
}

func (b *Builtin) prepareEdits(ctx context.Context, files []jmap, environment sandbox.Environment) ([]editStateEntry, []sandbox.Operation, error) {
	var states []editStateEntry
	var operations []sandbox.Operation
	for _, original := range files {
		file := jmap{}
		for key, value := range original {
			file[key] = value
		}
		path := ""
		if value, ok := file["path"]; ok {
			path, _ = jsonAsString(value)
		}
		key := receiptKey(environment, path)
		state, err := b.beginEdit(ctx, file, environment, path, key)
		if err == nil {
			var operation sandbox.Operation
			operation, err = parseOperation("edit", file, state)
			states = append(states, editStateEntry{key, state})
			if err == nil {
				operations = append(operations, operation)
				continue
			}
		}
		b.restoreEdits(states)
		return nil, nil, err
	}
	return states, operations, nil
}

func (b *Builtin) recordEditSections(states []editStateEntry, output sandbox.Output) {
	if output.ExitCode != 0 || output.Truncated || len(output.Stdout) > structuredStdoutLimit {
		return
	}
	parts := strings.Split(output.Stdout, "\nFile-Index: ")
	for _, section := range parts[1:] {
		indexText, body, found := strings.Cut(section, "\n")
		if !found {
			continue
		}
		index, err := strconv.ParseUint(indexText, 10, 64)
		if err != nil || index >= uint64(len(states)) {
			continue
		}
		state := states[index]
		b.recordEditPreview(state.key, body, state.state.event, state.state.explicit)
	}
}

func (b *Builtin) recordEditPreview(path, stdout string, event uint64, carry bool) {
	if len(stdout) > structuredStdoutLimit {
		return
	}
	version, receipts := previewReceipts(stdout, carry)
	if version == "" {
		return
	}
	b.receipts.mu.Lock()
	for _, r := range receipts {
		b.receipts.book.recordRead(path, receipt{version, r[0], r[1]}, event)
	}
	b.receipts.mu.Unlock()
}

func (b *Builtin) failureError(path string, edit *editState, err error) error {
	if b.name == "edit" {
		return editFailure(path, edit.receipts, err)
	}
	return err
}

func (b *Builtin) recordSuccess(receiptPath string, edit *editState, stdout string, readEvent uint64) error {
	if b.name == "read" {
		b.recordReadOutput(receiptPath, stdout, readEvent)
	}
	if b.name == "edit" {
		b.recordEditPreview(receiptPath, stdout, edit.event, edit.explicit)
	}
	return nil
}

type renderedResult struct {
	text   string
	failed bool
}

type capturePresentation struct {
	capture *Capture
	warning string
}

func (b *Builtin) renderResult(ctx context.Context, output *sandbox.Output, shellCommand *string, shellReads []shellRead, presentation *capturePresentation, environment sandbox.Environment) (renderedResult, error) {
	if b.name == "read" {
		truncatedLine := ""
		if output.Truncated {
			truncatedLine = "truncated: true\n"
		}
		return renderedResult{
			text:   fmt.Sprintf("exit_code: %d\n%s%s", output.ExitCode, truncatedLine, output.Stdout),
			failed: output.ExitCode != 0,
		}, nil
	}
	truncated := output.Truncated
	if shellCommand != nil {
		truncated = truncated || shellTailStart(shellBody(*output)) > 0
	} else {
		truncated = truncated || len(output.Stdout) > structuredStdoutLimit || len(output.Stderr) > 12_000
	}
	var receiptNotes []string
	var capture *Capture
	if presentation != nil {
		if presentation.warning != "" {
			receiptNotes = append(receiptNotes, presentation.warning)
		} else {
			capture = presentation.capture
		}
	}
	if output.ExitCode == 0 && shellReads != nil {
		if truncated {
			receiptNotes = append(receiptNotes, "note: "+shellReadNotice(shellReads))
		} else {
			receiptNotes = recordShellReadReceipts(ctx, environment, b.receipts, shellReads)
		}
	}
	status := -1
	if shellCommand != nil {
		status = int(shellStatusOf(*shellCommand, output.ExitCode, output.Stderr))
	}
	text := renderOutput(shellCommand, status, shellReads == nil, receiptNotes, *output, truncated, capture)
	failedResult := false
	if status >= 0 {
		switch shellStatus(status) {
		case shellOK, shellNoMatch, shellSigPipe:
			failedResult = false
		case shellFailed:
			failedResult = true
		}
	} else {
		failedResult = output.ExitCode != 0
	}
	return renderedResult{text: text, failed: failedResult}, nil
}

func (b *Builtin) shellRequest(m jmap) (*profile, *string, error) {
	if b.name != "bash" {
		return nil, nil, nil
	}
	if value, ok := m["timeout_ms"]; ok {
		if number, ok := jsonAsUint(value); ok && number == 0 {
			return nil, nil, denied(fmt.Sprintf("shell timeout_ms must be between 1 and %d; omit it for the %d ms default", sandbox.MaxShellTimeoutMS, sandbox.DefaultShellTimeoutMS))
		}
	}
	if _, ok := m["timeout_ms"]; !ok {
		m["timeout_ms"] = jsonNumberValue(sandbox.DefaultShellTimeoutMS)
	}
	if value, ok := m["timeout_ms"]; ok {
		if number, ok := jsonAsInt64(value); ok && number < 0 {
			return nil, nil, denied(fmt.Sprintf("shell timeout_ms must be between 1 and %d", sandbox.MaxShellTimeoutMS))
		}
	}
	reduceOutput, err := takeReduceOutput(m)
	if err != nil {
		return nil, nil, err
	}
	var command *string
	if value, ok := m["command"]; ok {
		if text, ok := jsonAsString(value); ok {
			copied := text
			command = &copied
		}
	}
	var reduction *profile
	if reduceOutput && command != nil {
		if classified, ok := classify(*command); ok {
			reduction = &classified
		}
	}
	return reduction, command, nil
}

func schemaError(message string) error {
	return denied("arguments do not match the tool schema: " + message)
}

func requireStringField(m jmap, field string) (string, error) {
	value, ok := m[field]
	if !ok {
		return "", schemaError("missing field `" + field + "`")
	}
	text, ok := jsonAsString(value)
	if !ok {
		return "", schemaError("invalid type for field `" + field + "`, expected a string")
	}
	return text, nil
}

func optionalStringField(m jmap, field, fallback string) (string, error) {
	value, ok := m[field]
	if !ok {
		return fallback, nil
	}
	text, ok := jsonAsString(value)
	if !ok {
		return "", schemaError("invalid type for field `" + field + "`, expected a string")
	}
	return text, nil
}

func requireUintField(m jmap, field string) (uint64, error) {
	value, ok := m[field]
	if !ok {
		return 0, schemaError("missing field `" + field + "`")
	}
	number, ok := jsonAsUint(value)
	if !ok {
		return 0, schemaError("invalid type for field `" + field + "`, expected an unsigned integer")
	}
	return number, nil
}

// Indices cross into sandbox operations as ints, never as wrapped uint64s.
func requireIndexField(m jmap, field string) (int, error) {
	n, err := requireUintField(m, field)
	if err != nil {
		return 0, err
	}
	if n > math.MaxInt {
		return 0, schemaError("field `" + field + "` is too large")
	}
	return int(n), nil
}

func optionalIndexField(m jmap, field string, fallback int) (int, error) {
	if _, present := m[field]; !present {
		return fallback, nil
	}
	return requireIndexField(m, field)
}

func optionalBoolField(m jmap, field string, fallback bool) (bool, error) {
	value, ok := m[field]
	if !ok {
		return fallback, nil
	}
	flag, ok := jsonAsBool(value)
	if !ok {
		return false, schemaError("invalid type for field `" + field + "`, expected a boolean")
	}
	return flag, nil
}

func optionalStringArray(m jmap, field string) ([]string, error) {
	value, ok := m[field]
	if !ok {
		return nil, nil
	}
	items, ok := jsonStringArray(value)
	if !ok {
		return nil, schemaError("invalid type for field `" + field + "`, expected an array of strings")
	}
	return items, nil
}

func rejectUnknown(m jmap, allowed ...string) error {
	for _, key := range mapKeysSorted(m) {
		if !slices.Contains(allowed, key) {
			return unknownArgument("")
		}
	}
	return nil
}

func parseOperation(name string, m jmap, edit editState) (sandbox.Operation, error) {
	switch name {
	case "bash":
		if err := rejectUnknown(m, "command", "timeout_ms"); err != nil {
			return sandbox.Operation{}, err
		}
		command, err := requireStringField(m, "command")
		if err != nil {
			return sandbox.Operation{}, err
		}
		timeout, err := requireUintField(m, "timeout_ms")
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{Kind: sandbox.OpShell, Command: command, TimeoutMS: timeout}, nil
	case "write":
		if err := rejectUnknown(m, "path", "content"); err != nil {
			return sandbox.Operation{}, err
		}
		path, err := requireStringField(m, "path")
		if err != nil {
			return sandbox.Operation{}, err
		}
		content, err := requireStringField(m, "content")
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{Kind: sandbox.OpWrite, Path: path, Content: content}, nil
	case "read":
		if err := rejectUnknown(m, "path", "offset", "limit"); err != nil {
			return sandbox.Operation{}, err
		}
		path, err := requireStringField(m, "path")
		if err != nil {
			return sandbox.Operation{}, err
		}
		offset, err := requireIndexField(m, "offset")
		if err != nil {
			return sandbox.Operation{}, err
		}
		limit, err := requireIndexField(m, "limit")
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{Kind: sandbox.OpRead, Path: path, Offset: offset, Limit: limit}, nil
	case "search":
		if err := rejectUnknown(m, "path", "query", "queries", "kind", "limit", "include", "exclude", "regex", "case_insensitive", "context", "files_only"); err != nil {
			return sandbox.Operation{}, err
		}
		path, err := requireStringField(m, "path")
		if err != nil {
			return sandbox.Operation{}, err
		}
		query, err := optionalStringField(m, "query", "")
		if err != nil {
			return sandbox.Operation{}, err
		}
		queries, err := optionalStringArray(m, "queries")
		if err != nil {
			return sandbox.Operation{}, err
		}
		kindText, err := optionalStringField(m, "kind", "text")
		if err != nil {
			return sandbox.Operation{}, err
		}
		var kind sandbox.SearchKind
		switch kindText {
		case "files":
			kind = sandbox.SearchFiles
		case "text":
			kind = sandbox.SearchText
		case "declarations":
			kind = sandbox.SearchDeclarations
		default:
			return sandbox.Operation{}, schemaError("unknown variant `" + kindText + "` for field `kind`")
		}
		limit, err := optionalIndexField(m, "limit", 100)
		if err != nil {
			return sandbox.Operation{}, err
		}
		include, err := optionalStringArray(m, "include")
		if err != nil {
			return sandbox.Operation{}, err
		}
		exclude, err := optionalStringArray(m, "exclude")
		if err != nil {
			return sandbox.Operation{}, err
		}
		regular, err := optionalBoolField(m, "regex", false)
		if err != nil {
			return sandbox.Operation{}, err
		}
		caseInsensitive, err := optionalBoolField(m, "case_insensitive", false)
		if err != nil {
			return sandbox.Operation{}, err
		}
		contextLines, err := optionalIndexField(m, "context", 0)
		if err != nil {
			return sandbox.Operation{}, err
		}
		filesOnly, err := optionalBoolField(m, "files_only", false)
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{
			Kind: sandbox.OpSearch, Path: path, Query: query, Queries: queries, SearchKind: kind,
			Limit: limit, Include: include, Exclude: exclude, Regex: regular,
			CaseInsensitive: caseInsensitive, Context: contextLines, FilesOnly: filesOnly,
		}, nil
	case "ast_search":
		if err := rejectUnknown(m, "path", "pattern", "language", "limit"); err != nil {
			return sandbox.Operation{}, err
		}
		path, err := requireStringField(m, "path")
		if err != nil {
			return sandbox.Operation{}, err
		}
		pattern, err := requireStringField(m, "pattern")
		if err != nil {
			return sandbox.Operation{}, err
		}
		language, err := requireStringField(m, "language")
		if err != nil {
			return sandbox.Operation{}, err
		}
		limit, err := optionalIndexField(m, "limit", 100)
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{
			Kind: sandbox.OpASTSearch, Path: path, Pattern: pattern, Language: language, Limit: limit,
		}, nil
	case "edit":
		if err := rejectUnknown(m, "path", "old_text", "new_text", "edits", "expected_sha256", "read_start", "read_end", "read_ranges"); err != nil {
			return sandbox.Operation{}, err
		}
		path, err := requireStringField(m, "path")
		if err != nil {
			return sandbox.Operation{}, err
		}
		version, err := requireStringField(m, "expected_sha256")
		if err != nil {
			return sandbox.Operation{}, err
		}
		readStart, err := requireIndexField(m, "read_start")
		if err != nil {
			return sandbox.Operation{}, err
		}
		readEnd, err := requireIndexField(m, "read_end")
		if err != nil {
			return sandbox.Operation{}, err
		}
		var ranges []sandbox.ReadRange
		if value, ok := m["read_ranges"]; ok {
			items, ok := jsonParseArray(value)
			if !ok {
				return sandbox.Operation{}, schemaError("invalid type for field `read_ranges`")
			}
			for _, item := range items {
				entry, ok := jsonParseObject(item)
				if !ok {
					return sandbox.Operation{}, schemaError("invalid read range")
				}
				start, err := requireIndexField(entry, "start")
				if err != nil {
					return sandbox.Operation{}, err
				}
				end, err := requireIndexField(entry, "end")
				if err != nil {
					return sandbox.Operation{}, err
				}
				ranges = append(ranges, sandbox.ReadRange{Start: start, End: end})
			}
		}
		if edit.batch {
			editsValue, ok := m["edits"]
			if !ok {
				return sandbox.Operation{}, schemaError("missing field `edits`")
			}
			items, ok := jsonParseArray(editsValue)
			if !ok {
				return sandbox.Operation{}, schemaError("invalid type for field `edits`")
			}
			var entries []sandbox.EditEntry
			for _, item := range items {
				entry, ok := jsonParseObject(item)
				if !ok {
					return sandbox.Operation{}, schemaError("invalid edit entry")
				}
				oldText, err := requireStringField(entry, "old_text")
				if err != nil {
					return sandbox.Operation{}, err
				}
				newText, err := requireStringField(entry, "new_text")
				if err != nil {
					return sandbox.Operation{}, err
				}
				entries = append(entries, sandbox.EditEntry{OldText: oldText, NewText: newText})
			}
			return sandbox.Operation{
				Kind: sandbox.OpVerifiedEditBatch, Path: path, Edits: entries,
				ExpectedSHA256: version, ReadStart: readStart, ReadEnd: readEnd, ReadRanges: ranges,
			}, nil
		}
		oldText, err := requireStringField(m, "old_text")
		if err != nil {
			return sandbox.Operation{}, err
		}
		newText, err := requireStringField(m, "new_text")
		if err != nil {
			return sandbox.Operation{}, err
		}
		return sandbox.Operation{
			Kind: sandbox.OpVerifiedEdit, Path: path, OldText: oldText, NewText: newText,
			ExpectedSHA256: version, ReadStart: readStart, ReadEnd: readEnd, ReadRanges: ranges,
		}, nil
	}
	return sandbox.Operation{}, denied("unknown tool " + rustQuote(name))
}

func (b *Builtin) beginPlainReceipt(receiptPath string) uint64 {
	if b.name != "read" && b.name != "write" {
		return 0
	}
	b.receipts.mu.Lock()
	defer b.receipts.mu.Unlock()
	if b.name == "read" {
		return b.receipts.book.beginRead(receiptPath)
	}
	b.receipts.book.beginMutation(receiptPath)
	return 0
}

func (b *Builtin) recordReadOutput(receiptPath, stdout string, event uint64) {
	if strings.HasPrefix(stdout, "Document-Format: ") {
		b.receipts.mu.Lock()
		current, ok := b.receipts.book.Events[receiptPath]
		if (!ok && event == 0) || ok && current == event {
			b.receipts.book.beginMutation(receiptPath)
		}
		b.receipts.mu.Unlock()
		return
	}
	value, ok := parseReadReceipt(stdout)
	if !ok {
		return
	}
	b.receipts.mu.Lock()
	b.receipts.book.recordRead(receiptPath, value, event)
	b.receipts.mu.Unlock()
}

func classifyInspection(operation sandbox.Operation) sandbox.Operation {
	if operation.Kind != sandbox.OpShell {
		return operation
	}
	query, ok := policy.ClassifyInspection(operation.Command)
	if !ok {
		return operation
	}
	timeout := operation.TimeoutMS
	if timeout == 0 {
		timeout = 10_000
	} else {
		timeout = min(timeout, maxInspectionTimeoutMS)
	}
	return sandbox.Operation{Kind: sandbox.OpInspect, Inspection: query, TimeoutMS: timeout}
}

const maxInspectionTimeoutMS = 120_000

type editState struct {
	receipts []receipt
	explicit bool
	event    uint64
	batch    bool
}

func (e editState) restore(box *receiptsBox, path string) {
	restoreEditReceipt(box, path, e.receipts, e.explicit, e.event)
}

func (b *Builtin) beginEdit(ctx context.Context, m jmap, environment sandbox.Environment, path, receiptPath string) (editState, error) {
	batch, err := validateEditArguments(m)
	if err != nil {
		return editState{}, err
	}
	b.receipts.mu.Lock()
	taken, event := b.receipts.book.beginMutation(receiptPath)
	if b.receipts.book.ExplicitEditsOnly && len(taken) == 0 {
		b.receipts.mu.Unlock()
		return editState{}, missingReceiptError(path, "Spore edits require a displayed read range.")
	}
	b.receipts.mu.Unlock()
	explicit := len(taken) > 0
	receipts := taken
	if !explicit {
		internal, err := internalReadReceipt(ctx, environment, path)
		if err != nil {
			return editState{}, err
		}
		receipts = []receipt{internal}
	}
	if len(receipts) == 0 {
		return editState{}, denied("edit has no read range")
	}
	first := receipts[0]
	m["expected_sha256"] = jsonStringValue(first.Version)
	m["read_start"] = jsonNumberValue(first.Start)
	m["read_end"] = jsonNumberValue(first.End)
	items := make([]jsontext.Value, 0, len(receipts))
	for _, value := range receipts {
		items = append(items, jsontext.Value(marshalJSON(map[string]any{"start": value.Start, "end": value.End})))
	}
	m["read_ranges"] = jsonArrayValue(items)
	return editState{receipts, explicit, event, batch}, nil
}

func validateShellRequest(command string, timeoutMS uint64) error {
	if command == "" {
		return denied("shell command must not be empty")
	}
	if len(command) > 65_536 {
		return denied(fmt.Sprintf("shell command is %d bytes; the maximum is 65536", len(command)))
	}
	if sleepPollingDenied(command) {
		return denied(sleepPollingMessage)
	}
	if timeoutMS > sandbox.MaxShellTimeoutMS {
		return denied(fmt.Sprintf("shell timeout_ms must be between 1 and %d; got %d. Omit it for the %d ms default.", sandbox.MaxShellTimeoutMS, timeoutMS, sandbox.DefaultShellTimeoutMS))
	}
	return nil
}

func shellBody(output sandbox.Output) string {
	var body strings.Builder
	if strings.TrimSpace(output.Stderr) != "" {
		body.WriteString("stderr:\n")
		body.WriteString(output.Stderr)
		if !strings.HasSuffix(body.String(), "\n") {
			body.WriteByte('\n')
		}
	}
	if strings.TrimSpace(output.Stdout) != "" {
		body.WriteString("stdout:\n")
		body.WriteString(output.Stdout)
	}
	return body.String()
}

func shellTailStart(text string) int {
	start := max(len(text)-50*1024, 0)
	for start < len(text) && !utf8.RuneStart(text[start]) {
		start++
	}
	trimmed := strings.TrimSuffix(text, "\n")
	lineStart := 0
	newlines := 0
	for index := len(trimmed) - 1; index >= 0; index-- {
		if trimmed[index] == '\n' {
			newlines++
			if newlines == 2000 {
				lineStart = index + 1
				break
			}
		}
	}
	return max(start, lineStart)
}

func validateEditFiles(m jmap, environment sandbox.Environment) ([]jmap, error) {
	if len(m) != 1 {
		return nil, denied("files cannot be combined with single-file arguments")
	}
	value, ok := m["files"]
	if !ok {
		return nil, denied("files must contain between 1 and 16 entries")
	}
	files, ok := jsonParseArray(value)
	if !ok || len(files) == 0 || len(files) > 16 {
		return nil, denied("files must contain between 1 and 16 entries")
	}
	var out []jmap
	seen := map[string]bool{}
	count := 0
	for _, raw := range files {
		file, ok := jsonParseObject(raw)
		if !ok {
			return nil, denied("each files entry must be an object")
		}
		if _, err := validateEditArguments(file); err != nil {
			return nil, err
		}
		pathValue, ok := file["path"]
		if !ok {
			return nil, denied("each files entry requires string path")
		}
		path, ok := jsonAsString(pathValue)
		if !ok {
			return nil, denied("each files entry requires string path")
		}
		key := receiptKey(environment, path)
		if seen[key] {
			return nil, denied("files contains duplicate paths")
		}
		seen[key] = true
		hunks := 1
		if value, ok := file["edits"]; ok {
			if edits, ok := jsonParseArray(value); ok {
				hunks = len(edits)
			}
		}
		count += hunks
		out = append(out, file)
	}
	if count > 64 {
		return nil, denied("files exceeds 64 edit hunks")
	}
	return out, nil
}

func previewReceipts(stdout string, carry bool) (string, [][2]uint64) {
	lines := rustLines(stdout)
	lineCount := len(lines)
	var version string
	var receipts [][2]uint64
	for index := 0; index < len(lines); index++ {
		line := lines[index]
		if value, ok := strings.CutPrefix(line, "Version: "); ok {
			if len(value) == 64 && isHex(value) {
				version = value
			}
		} else if carry && strings.HasPrefix(line, "Carried-Range: ") {
			rest, _ := strings.CutPrefix(line, "Carried-Range: ")
			if start, end, ok := parseRangeLine(rest); ok && start > 0 && end >= start {
				receipts = append(receipts, [2]uint64{start, end})
			}
		} else if rest, ok := strings.CutPrefix(line, "Changed-Range: "); ok {
			if start, end, ok := parseRangeLine(rest); ok {
				if start != 0 && (end >= start || start == 1 && end == 0) && (end < start || end-start <= uint64(lineCount)) {
					valid := true
					expected := start
					for expected <= end {
						index++
						if index >= len(lines) || !strings.HasPrefix(lines[index], strconv.FormatUint(expected, 10)+": ") {
							valid = false
							break
						}
						expected++
					}
					if valid {
						receipts = append(receipts, [2]uint64{start, end})
					}
				}
			}
		}
	}
	return version, receipts
}

func parseRangeLine(rangeText string) (uint64, uint64, bool) {
	first, last, found := strings.Cut(rangeText, "-")
	if !found {
		return 0, 0, false
	}
	start, okStart := parseUintText(first)
	end, okEnd := parseUintText(last)
	if !okStart || !okEnd {
		return 0, 0, false
	}
	return start, end, true
}

func renderOutput(shellCommand *string, status int, plainRead bool, receiptNotes []string, output sandbox.Output, truncated bool, capture *Capture) string {
	var rendered strings.Builder
	if shellCommand != nil && status >= 0 {
		pushShellNotes(&rendered, *shellCommand, shellStatus(status), plainRead, output)
	}
	for _, note := range receiptNotes {
		rendered.WriteString(note)
	}
	fmt.Fprintf(&rendered, "exit_code: %d\n", output.ExitCode)
	if truncated {
		rendered.WriteString("truncated: true\n")
	}
	if shellCommand != nil {
		pushShellBody(&rendered, output, capture)
		return rendered.String()
	}
	hasStderr := strings.TrimSpace(output.Stderr) != ""
	if hasStderr {
		rendered.WriteString("stderr:\n")
		pushPreview(&rendered, output.Stderr, 12_000)
	}
	if strings.TrimSpace(output.Stdout) != "" {
		if hasStderr && !strings.HasSuffix(rendered.String(), "\n") {
			rendered.WriteByte('\n')
		}
		rendered.WriteString("stdout:\n")
		pushPreview(&rendered, output.Stdout, structuredStdoutLimit)
	}
	return rendered.String()
}

func pushShellNotes(rendered *strings.Builder, command string, status shellStatus, plainRead bool, output sandbox.Output) {
	pushShellStatus(rendered, command, status, output.ExitCode, output.Stdout, output.Stderr)
	if status == shellOK && testCommand(command) {
		rendered.WriteString("note: command exited 0. Inspect runner summaries before claiming test success. Stop after implementation, passing affected checks, and diff review. Report adjacent work as follow-ups.\n")
	}
	if (status == shellOK || status == shellNoMatch) && (SearchOnly(command) || SearchPipelineOnly(command)) {
		rendered.WriteString("note: use native `search` when advertised for bounded matches\n")
	}
	if plainRead && fileReadCommand(command) {
		rendered.WriteString("note: shell file reads do not create edit receipts; use `read` for files you intend to edit\n")
	}
}

func pushShellBody(rendered *strings.Builder, output sandbox.Output, capture *Capture) {
	body := shellBody(output)
	start := shellTailStart(body)
	if start > 0 || output.Truncated {
		lines := rustLines(output.Stderr)
		for index := len(lines) - 1; index >= 0; index-- {
			if strings.HasPrefix(lines[index], "Full output: ") {
				pushPreview(rendered, lines[index], 1024)
				rendered.WriteByte('\n')
				break
			}
		}
	}
	if capture != nil && !capture.Reduced {
		fmt.Fprintf(rendered, "Private raw capture: %s. Retained until host removal.\n", capture.Reference)
	}
	rendered.WriteString(body[start:])
}

// InspectTool is the fixed read-only host inspection tool.
type InspectTool struct{}

// Inspect returns the inspect tool. Hosts append it only in inspection mode.
func Inspect() agent.Tool { return InspectTool{} }

func (InspectTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{
		Name:        "inspect",
		Description: "Read-only host inspection with fixed operations: uname, whoami, id, os_release, disk_usage, memory, uptime, processes, list_dir, systemctl_status. No shell, no file writes, and no arbitrary command execution are available. list_dir is limited to system roots (/etc, /proc, /sys, /var/log, /usr, /opt, /srv) and rejects the home directory and workspace.",
		Parameters: jsontext.Value(marshalJSON(map[string]any{
			"type": "object",
			"properties": map[string]any{
				"operation": map[string]any{
					"type": "string", "enum": inspectOperations,
					"description": "Fixed inspection to run.",
				},
				"path": map[string]any{
					"type": "string", "maxLength": 1024,
					"description": "Required for list_dir: an absolute path under /etc, /proc, /sys, /var/log, /usr, /opt, or /srv. Not accepted for any other operation.",
				},
				"unit": map[string]any{
					"type": "string", "maxLength": 256,
					"description": "Required for systemctl_status: a unit name. Not accepted for any other operation.",
				},
			},
			"required":             []string{"operation"},
			"additionalProperties": false,
		})),
	}
}
func (InspectTool) ReadOnly() bool     { return true }
func (InspectTool) ParallelSafe() bool { return true }
func (InspectTool) ResetSession()      {}
func (InspectTool) PromptSnippet() string {
	return "Read-only host inspection with fixed operations; no shell, writes, or arbitrary commands, and list_dir stays inside system roots."
}

func (InspectTool) Execute(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error) {
	name, command, err := parseInspection(arguments)
	if err != nil {
		return "", err
	}
	output, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpInspect, Inspection: command, TimeoutMS: 10_000})
	if err != nil {
		return "", err
	}
	truncated := output.Truncated || len(output.Stdout) > inspectOutputLimit || len(output.Stderr) > inspectOutputLimit
	var rendered strings.Builder
	fmt.Fprintf(&rendered, "operation: %s\n", name)
	if output.Stdout != "" {
		pushPreview(&rendered, output.Stdout, inspectOutputLimit)
		if !strings.HasSuffix(rendered.String(), "\n") {
			rendered.WriteByte('\n')
		}
	}
	if output.Stderr != "" {
		rendered.WriteString("stderr:\n")
		pushPreview(&rendered, output.Stderr, inspectOutputLimit)
		if !strings.HasSuffix(rendered.String(), "\n") {
			rendered.WriteByte('\n')
		}
	}
	if truncated {
		rendered.WriteString("truncated: true\n")
	}
	if output.ExitCode != 0 {
		return "", failed(rendered.String())
	}
	return rendered.String(), nil
}

func rustLines(text string) []string {
	if text == "" {
		return nil
	}
	text = strings.TrimSuffix(text, "\n")
	lines := strings.Split(text, "\n")
	for i, line := range lines {
		lines[i] = strings.TrimSuffix(line, "\r")
	}
	return lines
}
