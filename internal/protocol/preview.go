package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"maps"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"
)

// Previews are display-only. None of these functions produce wire data.

const (
	maxPreviewLines   = 200
	maxPreviewBytes   = 32 * 1024
	maxDiffCells      = 40_000
	maxErrorBytes     = 8 * 1024
	maxPreviewHunks   = 64
	agentOutputLines  = 2_000
	writeTruncatedTag = "… write preview truncated"
	editTruncatedTag  = "… edit preview truncated"
)

// Hunk is one replacement of an edit.
type Hunk struct{ Old, New string }

// splitLines splits at "\n" or "\r\n" and drops the final empty line.
func splitLines(text string) []string {
	var lines []string
	for line := range strings.Lines(text) {
		if rest, ok := strings.CutSuffix(line, "\n"); ok {
			line = strings.TrimSuffix(rest, "\r")
		}
		lines = append(lines, line)
	}
	return lines
}

func floorRune(text string, index int) int {
	index = min(index, len(text))
	for index > 0 && index < len(text) && !utf8.RuneStart(text[index]) {
		index--
	}
	return index
}

// previewBody collects lines under the line and byte bounds.
type previewBody struct {
	text         strings.Builder
	lines, bytes int
	truncated    bool
}

// push adds one line. It returns false when the preview is full.
func (b *previewBody) push(line string) bool {
	if b.lines >= maxPreviewLines {
		b.truncated = true
		return false
	}
	needed, available := len(line)+1, max(maxPreviewBytes-b.bytes, 0)
	if needed > available {
		if available > 1 {
			cut := floorRune(line, available-1)
			b.text.WriteString("\n" + line[:cut])
			b.bytes += cut + 1
			b.lines++
		}
		b.truncated = true
		return false
	}
	b.text.WriteString("\n" + line)
	b.bytes += needed
	b.lines++
	return true
}

func (b *previewBody) finish(marker string) string {
	if b.truncated {
		b.text.WriteString("\n" + marker)
	}
	return b.text.String()
}

// WritePreview shows the new file content as plain lines.
func WritePreview(path, content string) string {
	var body previewBody
	body.text.WriteString("write " + path + " · running")
	for _, line := range splitLines(content) {
		if !body.push(line) {
			break
		}
	}
	return body.finish(writeTruncatedTag)
}

// EditPreview shows the hunks of an edit as a bounded line diff.
func EditPreview(path string, hunks []Hunk) string {
	var body previewBody
	body.text.WriteString("edit " + path + " · running")
	for index, hunk := range hunks {
		if len(hunks) > 1 {
			if !body.push(fmt.Sprintf("@@ edit %d @@", index+1)) {
				break
			}
		} else if !body.push("--- "+path) || !body.push("+++ "+path) {
			break
		}
		lines, truncated := diffLines(hunk.Old, hunk.New, max(maxPreviewLines-body.lines, 0))
		full := false
		for _, line := range lines {
			if !body.push(line) {
				full = true
				break
			}
		}
		if full || truncated {
			break
		}
	}
	return body.finish(editTruncatedTag)
}

// field returns a member of an object. It is nil for any other value.
func field(value jsontext.Value, name string) jsontext.Value {
	return object(value)[name]
}

func object(value jsontext.Value) map[string]jsontext.Value {
	var members map[string]jsontext.Value
	if value.Kind() != '{' || json.Unmarshal(value, &members, jsontext.AllowDuplicateNames(true), jsontext.AllowInvalidUTF8(true)) != nil {
		return nil
	}
	return members
}

func array(value jsontext.Value) ([]jsontext.Value, bool) {
	var items []jsontext.Value
	if value.Kind() != '[' || json.Unmarshal(value, &items, jsontext.AllowDuplicateNames(true), jsontext.AllowInvalidUTF8(true)) != nil {
		return nil, false
	}
	return items, true
}

func str(value jsontext.Value) (string, bool) {
	var text string
	if value.Kind() != '"' || json.Unmarshal(value, &text, jsontext.AllowInvalidUTF8(true)) != nil {
		return "", false
	}
	return text, true
}

func strOr(value jsontext.Value, fallback string) string {
	if text, ok := str(value); ok {
		return text
	}
	return fallback
}

// EditHunks reads an edits[] batch or one old_text/new_text pair.
func EditHunks(arguments jsontext.Value) ([]Hunk, bool) {
	edits, _ := array(field(arguments, "edits"))
	var hunks []Hunk
	for _, edit := range edits[:min(len(edits), maxPreviewHunks)] {
		old, okOld := str(field(edit, "old_text"))
		replacement, okNew := str(field(edit, "new_text"))
		if okOld && okNew {
			hunks = append(hunks, Hunk{old, replacement})
		}
	}
	if len(hunks) > 0 {
		return hunks, true
	}
	old, okOld := str(field(arguments, "old_text"))
	replacement, okNew := str(field(arguments, "new_text"))
	return []Hunk{{old, replacement}}, okOld && okNew
}

// ToolPreview builds the preview of a write or edit call.
func ToolPreview(name string, arguments jsontext.Value) (string, bool) {
	path := strings.TrimSpace(strOr(field(arguments, "path"), ""))
	if path == "" || len(path) > 1024 {
		return "", false
	}
	switch name {
	case "write":
		return WritePreview(path, strOr(field(arguments, "content"), "")), true
	case "edit":
		if hunks, ok := EditHunks(arguments); ok {
			return EditPreview(path, hunks), true
		}
	}
	return "", false
}

// clip returns the first line with text, bounded to limit runes.
func clip(text string, limit int) string {
	line := ""
	for _, candidate := range splitLines(text) {
		if line = strings.TrimSpace(candidate); line != "" {
			break
		}
	}
	if utf8.RuneCountInString(line) <= limit {
		return line
	}
	return string([]rune(line)[:limit]) + "…"
}

func indented(lines []string) string {
	out := make([]string, len(lines))
	for i, line := range lines {
		out[i] = "    " + line
	}
	return strings.Join(out, "\n")
}

// DelegateCall is the header of a delegate call, followed by the task text.
func DelegateCall(arguments jsontext.Value) string {
	header := "delegate " + strOr(field(arguments, "action"), "?")
	if id := strOr(field(arguments, "id"), ""); id != "" {
		header += " " + id
	}
	header += " · running"
	if task := strOr(field(arguments, "task"), ""); !isBlank(task) {
		return header + "\n" + indented(splitLines(task))
	}
	return header
}

func uintOr0(value jsontext.Value) uint64 {
	number, _ := uintValue(value)
	return number
}

func agentLine(agent jsontext.Value) string {
	status := strOr(field(agent, "status"), "?")
	mark := "✗"
	switch status {
	case "running":
		mark = "◐"
	case "completed":
		mark = "●"
	}
	line := mark + " " + strOr(field(agent, "id"), "?") + " " + status
	started, finished := uintOr0(field(agent, "started")), uintOr0(field(agent, "finished"))
	if started > 0 && finished >= started {
		line += fmt.Sprintf(" · %ds", finished-started)
	}
	if message := strOr(field(agent, "error"), ""); message != "" {
		line += "\n    error: " + clip(message, 120)
	}
	if output := strOr(field(agent, "output"), ""); !isBlank(output) {
		lines := splitLines(output)
		if len(lines) > agentOutputLines {
			lines = append(lines[:agentOutputLines], "…")
		}
		line += "\n" + indented(lines)
	}
	return line
}

func parsed(output string) (jsontext.Value, bool) {
	value := jsontext.Value(output)
	_, err := Canonical(value)
	return value, err == nil
}

// DelegateResult formats a successful delegate result.
func DelegateResult(output string) (string, bool) {
	value, ok := parsed(output)
	if !ok {
		return "", false
	}
	var lines []string
	events, isList := array(field(value, "events"))
	if !isList {
		events, isList = array(field(value, "agents"))
	}
	switch {
	case isList:
		if len(events) == 0 {
			lines = append(lines, "no agent events")
		}
		for _, event := range events {
			lines = append(lines, agentLine(event))
		}
	case field(value, "event").Kind() == '{':
		lines = append(lines, agentLine(field(value, "event")))
	case field(value, "discarded").Kind() == 't':
		lines = append(lines, "discarded "+strOr(field(value, "id"), "?"))
	default:
		id, ok := str(field(value, "id"))
		if !ok {
			return "", false
		}
		lines = append(lines, id+" "+strOr(field(value, "status"), "done"))
	}
	if changes, ok := array(field(value, "changes")); ok {
		applied := ""
		if field(value, "applied").Kind() == 't' {
			applied = " · applied"
		}
		lines = append(lines, fmt.Sprintf("%d changed path(s)%s", len(changes), applied))
		for _, change := range changes[:min(len(changes), 8)] {
			lines = append(lines, "    "+strOr(field(change, "kind"), "?")+" "+strOr(field(change, "path"), "?"))
		}
	}
	return strings.Join(lines, "\n"), true
}

// ReadableOutput formats a JSON tool result.
func ReadableOutput(name, output string) (string, bool) {
	switch name {
	case "delegate":
		return DelegateResult(output)
	case "discover_resources":
		value, ok := parsed(output)
		if ok && value.Kind() == '{' && field(value, "parameters").Kind() != '{' && field(value, "results").Kind() != '[' {
			return jsonLines(value, 0), true
		}
		return discoverResult(output)
	case "discover_tools":
		return discoverResult(output)
	case "resources", "jobs", "mcp":
		value, ok := parsed(output)
		if !ok || value.Kind() != '{' && value.Kind() != '[' {
			return "", false
		}
		return jsonLines(value, 0), true
	}
	return "", false
}

func isContainer(value jsontext.Value) bool { return value.Kind() == '{' || value.Kind() == '[' }

func jsonLines(value jsontext.Value, depth int) string {
	pad := strings.Repeat("    ", depth)
	var lines []string
	switch value.Kind() {
	case '{':
		members := object(value)
		for _, key := range slices.Sorted(maps.Keys(members)) {
			if member := members[key]; isContainer(member) {
				lines = append(lines, pad+key+"\n"+jsonLines(member, depth+1))
			} else {
				lines = append(lines, pad+key+": "+scalar(member))
			}
		}
	case '[':
		items, _ := array(value)
		for _, item := range items[:min(len(items), 40)] {
			if isContainer(item) {
				lines = append(lines, pad+"-\n"+jsonLines(item, depth+1))
			} else {
				lines = append(lines, pad+"- "+scalar(item))
			}
		}
	default:
		return pad + scalar(value)
	}
	return strings.Join(lines, "\n")
}

func scalar(value jsontext.Value) string {
	switch value.Kind() {
	case '"':
		return strOr(value, "")
	case 'n':
		return "none"
	}
	text, err := Canonical(value)
	if err != nil {
		return string(value)
	}
	return string(text)
}

func discoverResult(output string) (string, bool) {
	value, ok := parsed(output)
	if !ok {
		return "", false
	}
	if results, ok := array(field(value, "results")); ok {
		return searchResults(value, results), true
	}
	name, ok := str(field(value, "name"))
	if !ok {
		return "", false
	}
	lines := []string{name}
	if description, ok := str(field(value, "description")); ok {
		lines = append(lines, "    "+clip(description, 200))
	}
	parameters := field(value, "parameters")
	if properties := field(parameters, "properties"); properties.Kind() == '{' {
		required := stringItems(field(parameters, "required"))
		lines = append(lines, "    parameters")
		members := object(properties)
		for _, name := range slices.Sorted(maps.Keys(members)) {
			lines = append(lines, parameterLine(name, members[name], required))
		}
	}
	return strings.Join(lines, "\n"), true
}

func searchResults(value jsontext.Value, results []jsontext.Value) string {
	label := "tool(s)"
	if strOr(field(value, "type"), "") == "Resource" {
		label = "resource(s)"
	}
	lines := []string{strconv.Itoa(len(results)) + " matching " + label + " · " + strOr(field(value, "catalog_scope"), "session catalog")}
	for _, result := range results[:min(len(results), 20)] {
		loaded := ""
		if field(result, "loaded").Kind() == 't' {
			loaded = " · loaded"
		}
		lines = append(lines, strOr(field(result, "name"), "?")+loaded,
			"    "+clip(strOr(field(result, "description"), ""), 160))
	}
	return strings.Join(lines, "\n")
}

func stringItems(value jsontext.Value) []string {
	items, _ := array(value)
	var out []string
	for _, item := range items {
		if text, ok := str(item); ok {
			out = append(out, text)
		}
	}
	return out
}

func parameterLine(name string, schema jsontext.Value, required []string) string {
	line := "        " + name + ": " + strOr(field(schema, "type"), "any")
	if choices := stringItems(field(schema, "enum")); len(choices) > 0 {
		line += " (" + strings.Join(choices, "|") + ")"
	}
	if slices.Contains(required, name) {
		line += " required"
	}
	return line
}

// Range is a one-based, inclusive span of file lines.
type Range struct{ First, Last uint64 }

// MatchRanges reads the spans that a verified edit reports.
func MatchRanges(output string) ([]Range, bool) {
	var ranges []Range
	for _, line := range splitLines(output) {
		spans, ok := strings.CutPrefix(line, "Match-Range: ")
		if !ok {
			spans, ok = strings.CutPrefix(line, "Match-Ranges: ")
		}
		if !ok {
			continue
		}
		if ranges != nil {
			return nil, false
		}
		for span := range strings.SplitSeq(spans, ",") {
			first, last, ok := strings.Cut(strings.TrimSpace(span), "-")
			from, err1 := strconv.ParseUint(strings.TrimPrefix(first, "+"), 10, 64)
			to, err2 := strconv.ParseUint(strings.TrimPrefix(last, "+"), 10, 64)
			if !ok || err1 != nil || err2 != nil || from == 0 || from > to {
				return nil, false
			}
			ranges = append(ranges, Range{from, to})
		}
	}
	return ranges, ranges != nil
}

// NumberPreview adds file line numbers to diff lines. It returns the preview
// unchanged when the range count differs from the hunk count.
func NumberPreview(preview string, ranges []Range) string {
	headers := 0
	for _, line := range splitLines(preview) {
		if strings.HasPrefix(line, "@@ edit ") {
			headers++
		}
	}
	if len(ranges) != max(headers, 1) {
		return preview
	}
	batch, active, next := headers > 0, false, 0
	var old, added uint64
	lines := strings.Split(preview, "\n")
	for i, line := range lines {
		switch {
		case batch && strings.HasPrefix(line, "@@ edit "):
			old, added, active = ranges[next].First, ranges[next].First, true
			next++
		case !batch && !active && strings.HasPrefix(line, "+++"):
			old, added, active = ranges[0].First, ranges[0].First, true
		case !active || line == "":
		case line[0] == '-':
			lines[i] = fmt.Sprintf("-%d: %s", old, line[1:])
			old++
		case line[0] == '+':
			lines[i] = fmt.Sprintf("+%d: %s", added, line[1:])
			added++
		case line[0] == ' ':
			lines[i] = fmt.Sprintf(" %d: %s", old, line[1:])
			old++
			added++
		}
	}
	return strings.Join(lines, "\n")
}

func prefixLines(prefix string, lines []string) []string {
	out := make([]string, len(lines))
	for i, line := range lines {
		out[i] = prefix + line
	}
	return out
}

func diffLines(old, replacement string, limit int) ([]string, bool) {
	a, b := splitLines(old), splitLines(replacement)
	prefix := 0
	for prefix < len(a) && prefix < len(b) && a[prefix] == b[prefix] {
		prefix++
	}
	suffix := 0
	for suffix < len(a)-prefix && suffix < len(b)-prefix && a[len(a)-1-suffix] == b[len(b)-1-suffix] {
		suffix++
	}
	lines := prefixLines(" ", a[:min(prefix, limit+1)])
	lines = append(lines, middleLines(a[prefix:len(a)-suffix], b[prefix:len(b)-suffix])...)
	tail := a[len(a)-suffix:]
	lines = append(lines, prefixLines(" ", tail[:min(len(tail), limit+1)])...)
	if len(lines) > limit {
		return lines[:limit], true
	}
	return lines, false
}

// middleLines uses a longest common subsequence while the table stays small.
func middleLines(old, added []string) []string {
	rows, columns := len(old), len(added)
	if rows == 0 || columns == 0 {
		return append(prefixLines("+", added), prefixLines("-", old)...)
	}
	if rows > maxDiffCells/columns {
		return append(prefixLines("-", old), prefixLines("+", added)...)
	}
	stride := columns + 1
	table := make([]uint32, (rows+1)*stride)
	for i := rows - 1; i >= 0; i-- {
		for j := columns - 1; j >= 0; j-- {
			if old[i] == added[j] {
				table[i*stride+j] = table[(i+1)*stride+j+1] + 1
			} else {
				table[i*stride+j] = max(table[(i+1)*stride+j], table[i*stride+j+1])
			}
		}
	}
	out := make([]string, 0, rows+columns)
	i, j := 0, 0
	for i < rows && j < columns {
		switch {
		case old[i] == added[j]:
			out = append(out, " "+old[i])
			i++
			j++
		case table[(i+1)*stride+j] >= table[i*stride+j+1]:
			out = append(out, "-"+old[i])
			i++
		default:
			out = append(out, "+"+added[j])
			j++
		}
	}
	out = append(out, prefixLines("-", old[i:])...)
	return append(out, prefixLines("+", added[j:])...)
}

// AppendErrorOutput adds the bounded error text of a failed tool.
func AppendErrorOutput(text, output string) string {
	if len(output) <= maxErrorBytes {
		return text + "\n" + output
	}
	return text + "\n" + output[:floorRune(output, maxErrorBytes)] + "\n… error output truncated"
}
