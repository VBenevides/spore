// `read` with `files[]`: several ranges share one bounded output.
package tools

import (
	"context"
	"fmt"
	"math"
	"strings"

	"github.com/VBenevides/spore/internal/sandbox"
)

type readRequest struct {
	path, key     string
	offset, limit uint64
}

type readOutcomeKind int

const (
	outcomeError readOutcomeKind = iota
	outcomeDocument
	outcomeDirectory
	outcomeText
	outcomeRaw
)

type readOutcome struct {
	kind      readOutcomeKind
	message   string
	denied    bool
	text      string
	truncated bool
	read      textRead
}

type textRead struct {
	version   string
	start     uint64
	end       uint64
	rows      []string
	truncated bool
}

type pendingReceipt struct {
	key     string
	receipt receipt
}

type readBatch struct {
	body      strings.Builder
	pending   []pendingReceipt
	documents []string
	truncated bool
	errors    int
}

type room struct {
	share, remaining int
}

const layoutReserve = 256

func (b *Builtin) executeReadFiles(ctx context.Context, arguments jmap, environment sandbox.Environment) (string, error) {
	requests, err := parseReadRequests(arguments, environment)
	if err != nil {
		return "", err
	}
	events, err := b.beginReads(requests)
	if err != nil {
		return "", err
	}
	outcomes := make([]readOutcome, 0, len(requests))
	for _, request := range requests {
		outcome, err := readOne(ctx, request, environment)
		if err != nil {
			return "", err
		}
		outcomes = append(outcomes, outcome)
	}
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	batch := renderBatch(requests, outcomes)
	output := batch.output()
	if err := b.recordReadBatch(ctx, events, batch); err != nil {
		return "", err
	}
	return output, nil
}

func (b *Builtin) beginReads(requests []readRequest) (map[string]uint64, error) {
	b.receipts.mu.Lock()
	defer b.receipts.mu.Unlock()
	events := map[string]uint64{}
	for _, request := range requests {
		if _, ok := events[request.key]; !ok {
			events[request.key] = b.receipts.book.beginRead(request.key)
		}
	}
	return events, nil
}

func (b *Builtin) recordReadBatch(ctx context.Context, events map[string]uint64, batch readBatch) error {
	if ctx.Err() == nil {
		b.receipts.mu.Lock()
		for _, pending := range batch.pending {
			if event, ok := events[pending.key]; ok {
				b.receipts.book.recordRead(pending.key, pending.receipt, event)
			}
		}
		for _, key := range batch.documents {
			b.receipts.book.beginMutation(key)
		}
		b.receipts.mu.Unlock()
	}
	if ctx.Err() != nil {
		return sandbox.ErrCancelled
	}
	return nil
}

func parseReadRequests(arguments jmap, environment sandbox.Environment) ([]readRequest, error) {
	value, ok := arguments["files"]
	if !ok {
		return nil, denied("files must be an array")
	}
	files, ok := jsonParseArray(value)
	if !ok {
		return nil, denied("files must be an array")
	}
	var requests []readRequest
	type seenKey struct {
		key           string
		offset, limit uint64
	}
	seen := map[seenKey]bool{}
	for _, raw := range files {
		entry, ok := jsonParseObject(raw)
		if !ok {
			return nil, denied("each files entry must be an object")
		}
		pathValue, ok := entry["path"]
		if !ok {
			return nil, denied("read requires a string path")
		}
		path, ok := jsonAsString(pathValue)
		if !ok {
			return nil, denied("read requires a string path")
		}
		number := func(name string, fallback uint64) uint64 {
			if value, ok := entry[name]; ok {
				if parsed, ok := jsonAsUint(value); ok {
					return parsed
				}
			}
			return fallback
		}
		offset := number("offset", 1)
		limit := number("limit", readLineCap)
		key := receiptKey(environment, path)
		seenKeyValue := seenKey{key, offset, limit}
		if seen[seenKeyValue] {
			continue
		}
		seen[seenKeyValue] = true
		requests = append(requests, readRequest{path, key, offset, limit})
	}
	return requests, nil
}

func readOne(ctx context.Context, request readRequest, environment sandbox.Environment) (readOutcome, error) {
	if ctx.Err() != nil {
		return readOutcome{}, sandbox.ErrCancelled
	}
	if request.offset > math.MaxInt || request.limit > math.MaxInt {
		return readOutcome{kind: outcomeError, message: "read range is too large", denied: true}, nil
	}
	output, err := environment.Execute(ctx, sandbox.Operation{
		Kind: sandbox.OpRead, Path: request.path, Offset: int(request.offset), Limit: int(request.limit),
	})
	if ctx.Err() != nil {
		return readOutcome{}, sandbox.ErrCancelled
	}
	if err != nil {
		if isCancelled(err) {
			return readOutcome{}, sandbox.ErrCancelled
		}
		deniedError := false
		if execution, ok := err.(*sandbox.Error); ok && execution.Kind == sandbox.KindDenied {
			deniedError = true
		}
		return readOutcome{kind: outcomeError, message: err.Error(), denied: deniedError}, nil
	}
	if output.ExitCode != 0 {
		return readOutcome{kind: outcomeError, message: readFailureMessage(output)}, nil
	}
	return classifyReadOutput(output.Stdout, output.Truncated), nil
}

func isCancelled(err error) bool {
	return err == sandbox.ErrCancelled || err != nil && err.Error() == sandbox.ErrCancelled.Error()
}

func readFailureMessage(output sandbox.Output) string {
	if strings.TrimSpace(output.Stderr) != "" {
		return output.Stderr
	}
	if strings.TrimSpace(output.Stdout) != "" {
		return output.Stdout
	}
	return fmt.Sprintf("read exited with code %d", output.ExitCode)
}

func classifyReadOutput(stdout string, truncated bool) readOutcome {
	if strings.HasPrefix(stdout, "Document-Format: ") {
		return readOutcome{kind: outcomeDocument, text: stdout, truncated: truncated}
	}
	if strings.HasPrefix(stdout, "Directory listing (") {
		return readOutcome{kind: outcomeDirectory, text: stdout, truncated: truncated}
	}
	if read, ok := parseTextOutput(stdout, truncated); ok {
		return readOutcome{kind: outcomeText, read: read}
	}
	return readOutcome{kind: outcomeRaw, text: stdout, truncated: truncated}
}

func parseTextOutput(stdout string, truncated bool) (textRead, bool) {
	lines := splitInclusive(stdout, '\n')
	if len(lines) < 2 {
		return textRead{}, false
	}
	version, ok := strings.CutPrefix(lines[0], "Version: ")
	if !ok {
		return textRead{}, false
	}
	version = strings.TrimRight(version, "\n")
	if len(version) != 64 {
		return textRead{}, false
	}
	for _, b := range []byte(version) {
		if (b < '0' || b > '9') && (b < 'a' || b > 'f') && (b < 'A' || b > 'F') {
			return textRead{}, false
		}
	}
	rangeLine, ok := strings.CutPrefix(lines[1], "Read-Range: ")
	if !ok {
		return textRead{}, false
	}
	rangeLine = strings.TrimRight(rangeLine, "\n")
	startText, endText, found := strings.Cut(rangeLine, "-")
	if !found {
		return textRead{}, false
	}
	start, okStart := parseUintText(startText)
	end, okEnd := parseUintText(endText)
	if !okStart || !okEnd {
		return textRead{}, false
	}
	return textRead{version: version, start: start, end: end, rows: lines[2:], truncated: truncated}, true
}

func parseUintText(text string) (uint64, bool) {
	// Rust integer parsing accepts an optional leading plus.
	text = strings.TrimPrefix(text, "+")
	if text == "" {
		return 0, false
	}
	return jsonWholeDigits([]byte(text))
}

func rowNumber(line string) (uint64, bool) {
	number, _, found := strings.Cut(line, ": ")
	if !found {
		return 0, false
	}
	value, ok := parseUintText(number)
	return value, ok
}

func floorBoundary(text string, limit int) int {
	end := min(limit, len(text))
	for end > 0 && end < len(text) && text[end]&0xc0 == 0x80 {
		end--
	}
	return end
}

// truncateText cuts at a line break when possible. The flag reports a cut.
func truncateText(text string, limit int) (string, bool) {
	if len(text) <= limit {
		return text, false
	}
	end := floorBoundary(text, limit)
	if index := strings.LastIndexByte(text[:end], '\n'); index >= 0 {
		end = index + 1
	}
	return text[:end], true
}

func ellipsizeText(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	return text[:floorBoundary(text, limit)] + "..."
}

func estimateRead(label string, outcome readOutcome) int {
	size := len(label)
	switch outcome.kind {
	case outcomeError:
		trimmed := strings.TrimSpace(outcome.message)
		if len(trimmed) > 2048 {
			trimmed = trimmed[:2048]
		}
		size += 220 + len(trimmed)
	case outcomeDocument, outcomeDirectory:
		size += 240 + len(outcome.text)
	case outcomeText:
		size += 240
		for _, row := range outcome.read.rows {
			size += len(row)
		}
	case outcomeRaw:
		size += 160 + len(outcome.text)
	}
	return size
}

func renderBatch(requests []readRequest, outcomes []readOutcome) readBatch {
	budget := 50*1024 - layoutReserve
	labels := make([]string, len(requests))
	for index, request := range requests {
		path := ellipsizeText(rustEscapeDebug(request.path), 240)
		labels[index] = fmt.Sprintf("=== [%d] %s ===\n", index+1, path)
	}
	reserveAfter := make([]int, len(outcomes))
	reserve := 0
	for index := len(outcomes) - 1; index >= 0; index-- {
		reserveAfter[index] = reserve
		reserve += min(estimateRead(labels[index], outcomes[index]), 512)
	}
	var batch readBatch
	for index, request := range requests {
		remaining := max(budget-batch.body.Len(), 0)
		label := labels[index]
		if len(label) >= remaining {
			break
		}
		share := max(remaining-reserveAfter[index], len(label)+1)
		share = min(share, remaining)
		batch.push(request, label, outcomes[index], room{share, remaining})
	}
	return batch
}

func rustEscapeDebug(text string) string {
	var out strings.Builder
	for _, r := range text {
		switch r {
		case '\\':
			out.WriteString(`\\`)
		case '"':
			out.WriteString(`\"`)
		case '\'':
			out.WriteString(`\'`)
		case '\n':
			out.WriteString(`\n`)
		case '\r':
			out.WriteString(`\r`)
		case '\t':
			out.WriteString(`\t`)
		default:
			if r < 0x20 || r == 0x7f {
				fmt.Fprintf(&out, "\\u{%x}", r)
			} else {
				out.WriteRune(r)
			}
		}
	}
	return out.String()
}

func labelledContent(label, text string, limit int) (string, string, bool) {
	content, cut := truncateText(text, max(limit, 0))
	var entry strings.Builder
	entry.WriteString(label)
	entry.WriteString(content)
	if content != "" && !strings.HasSuffix(content, "\n") {
		entry.WriteByte('\n')
	}
	return entry.String(), content, cut
}

func (b *readBatch) push(request readRequest, label string, outcome readOutcome, space room) {
	switch outcome.kind {
	case outcomeError:
		b.errorEntry(label, outcome.message, outcome.denied, space)
	case outcomeDocument:
		b.document(request, label, outcome.text, outcome.truncated, space)
	case outcomeDirectory:
		b.directory(request, label, outcome.text, outcome.truncated, space)
	case outcomeRaw:
		b.raw(label, outcome.text, outcome.truncated, space)
	case outcomeText:
		b.text(request, label, outcome.read, space)
	}
}

func (b *readBatch) appendEntry(entry string, limit int) bool {
	text, cut := truncateText(entry, max(limit, 0))
	b.body.WriteString(text)
	return cut
}

func (b *readBatch) errorEntry(entry, message string, deniedError bool, space room) {
	b.errors++
	entry += "error: " + ellipsizeText(strings.TrimSpace(message), 2048) + "\n"
	if deniedError {
		entry += "denied: true\n"
	}
	b.appendEntry(entry, space.share)
}

func (b *readBatch) document(request readRequest, label, text string, truncated bool, space room) {
	available := saturatingSub(space.share, len(label)+160)
	entry, _, cut := labelledContent(label, text, available)
	if cut || truncated {
		b.truncated = true
		entry += "truncated: true\n"
		entry += fmt.Sprintf("continue: offset=%d, limit=%d\n", request.offset, request.limit)
	}
	b.appendEntry(entry, space.remaining)
	b.documents = append(b.documents, request.key)
}

func (b *readBatch) directory(request readRequest, label, text string, truncated bool, space room) {
	available := saturatingSub(space.share, len(label)+160)
	entry, content, cut := labelledContent(label, text, available)
	if cut || truncated {
		b.truncated = true
		next := request.offset
		contentLines := strings.Split(content, "\n")
		if strings.HasSuffix(content, "\n") {
			contentLines = contentLines[:len(contentLines)-1]
		}
		for index := len(contentLines) - 1; index >= 0; index-- {
			if number, ok := rowNumber(contentLines[index]); ok {
				next = number + 1
				break
			}
		}
		entry += "truncated: true\n"
		entry += fmt.Sprintf("continue: offset=%d, limit=%d\n", next, request.limit)
	}
	b.appendEntry(entry, space.remaining)
}

func (b *readBatch) raw(label, text string, truncated bool, space room) {
	available := saturatingSub(space.share, len(label)+96)
	entry, _, cut := labelledContent(label, text, available)
	if cut || truncated {
		b.truncated = true
		entry += "truncated: true\n"
	}
	b.appendEntry(entry, space.remaining)
}

func (b *readBatch) text(request readRequest, label string, read textRead, space room) {
	prefix := label + "Version: " + read.version + "\n"
	available := saturatingSub(space.share, len(prefix)+192+48)
	kept, used := 0, 0
	for _, row := range read.rows {
		if used+len(row) > available {
			break
		}
		used += len(row)
		kept++
	}
	sharedCut := kept < len(read.rows)
	var visibleEnd uint64
	if kept > 0 {
		last := read.rows[kept-1]
		if number, ok := rowNumber(last); ok {
			visibleEnd = number
		} else {
			visibleEnd = read.end
		}
	}
	entryTruncated := read.truncated || sharedCut
	var entry strings.Builder
	entry.WriteString(prefix)
	fmt.Fprintf(&entry, "Read-Range: %d-%d\n", read.start, visibleEnd)
	for _, row := range read.rows[:kept] {
		entry.WriteString(row)
	}
	if entryTruncated {
		next := request.offset
		if kept > 0 {
			next = visibleEnd + 1
		}
		fmt.Fprintf(&entry, "truncated: true\ncontinue: offset=%d, limit=%d\n", next, request.limit)
	}
	b.truncated = b.truncated || entryTruncated
	// A cut entry earns no receipt, because part of it is invisible.
	if b.appendEntry(entry.String(), space.remaining) {
		b.truncated = true
		return
	}
	emptyReceipt := len(read.rows) == 0 && !read.truncated && read.start == 1 && read.end == 0
	if len(read.version) == 64 && (visibleEnd >= read.start || emptyReceipt) {
		b.pending = append(b.pending, pendingReceipt{request.key, receipt{read.version, read.start, visibleEnd}})
	}
}

func (b *readBatch) output() string {
	var output strings.Builder
	output.WriteString("exit_code: 0\n")
	if b.truncated {
		output.WriteString("truncated: true\n")
	}
	if b.errors > 0 {
		fmt.Fprintf(&output, "errors: %d\n", b.errors)
	}
	output.WriteString(b.body.String())
	return output.String()
}

func saturatingSub(value, amount int) int {
	if amount >= value {
		return 0
	}
	return value - amount
}
