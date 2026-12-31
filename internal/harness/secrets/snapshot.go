// Package secrets finds literal secrets on the host and removes them from text
// that leaves it. Values are never logged, stored, or used as tool authority.
package secrets

import (
	"cmp"
	"encoding/base64"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"slices"
	"strings"
	"sync"
	"unsafe"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Replacement is the text that hides a secret.
const Replacement = "[SECRET REDACTED]"

const (
	maxPatternBytes = 8 << 20
	// Shorter values give hex and partial Base64 forms that match ordinary text.
	minEncodedBytes = 8
)

// patterns is a sorted set of literal strings. It finds the longest pattern at a
// position without the memory of a trie or the cost of a large regexp.
type patterns struct {
	sorted  []string
	first   [256]bool
	longest int
	// single marks a pattern of one byte, and pairs the first two bytes of each
	// longer pattern. Together they skip almost every position without a search.
	single [256]bool
	pairs  [1 << 10]uint64
}

func newPatterns(set map[string]bool) patterns {
	var p patterns
	for text := range set {
		p.sorted = append(p.sorted, text)
		p.first[text[0]] = true
		if len(text) == 1 {
			p.single[text[0]] = true
		} else {
			pair := int(text[0])<<8 | int(text[1])
			p.pairs[pair>>6] |= 1 << (pair & 63)
		}
		p.longest = max(p.longest, len(text))
	}
	slices.Sort(p.sorted)
	return p
}

// may reports whether a pattern can start at i. It is small enough to inline.
func (p *patterns) may(text string, i int) bool {
	first := text[i]
	if !p.first[first] {
		return false
	}
	if p.single[first] {
		return true
	}
	if i+1 == len(text) {
		return false
	}
	pair := int(first)<<8 | int(text[i+1])
	return p.pairs[pair>>6]&(1<<(pair&63)) != 0
}

// match returns the length of the longest pattern that starts text, or 0.
func (p *patterns) match(text string) int {
	if text == "" || !p.may(text, 0) {
		return 0
	}
	text = text[:min(len(text), p.longest)]
	for text != "" {
		i, found := slices.BinarySearch(p.sorted, text)
		if found {
			return len(text)
		}
		if i == 0 {
			return 0
		}
		previous := p.sorted[i-1]
		common := 0
		for common < len(previous) && common < len(text) && previous[common] == text[common] {
			common++
		}
		if common == len(previous) {
			return common
		}
		text = text[:common]
	}
	return 0
}

// begins reports whether a longer pattern starts with text.
func (p *patterns) begins(text string) bool {
	i, found := slices.BinarySearch(p.sorted, text)
	if found {
		i++
	}
	return i < len(p.sorted) && strings.HasPrefix(p.sorted[i], text)
}

type span struct{ start, end int }

func (p *patterns) find(text string, spans []span) []span {
	for i := 0; i < len(text); {
		n := 0
		if p.may(text, i) {
			n = p.match(text[i:])
		}
		if n == 0 {
			i++
			continue
		}
		// Extend over a secret that overlaps this one, so its end is not shown.
		end := i + n
		for j := i + 1; j < end; j++ {
			if m := p.match(text[j:]); j+m > end {
				end = j + m
			}
		}
		spans = append(spans, span{i, end})
		i = end
	}
	return spans
}

// A decoder yields each decoded byte with the source range that it came from.
type decoder func(text string, yield func(b byte, start, end int))

// percentDecoded decodes percent escapes.
func percentDecoded(text string, yield func(byte, int, int)) {
	for i := 0; i < len(text); {
		if text[i] == '%' && i+2 < len(text) {
			if decoded, err := hex.DecodeString(text[i+1 : i+3]); err == nil {
				yield(decoded[0], i, i+3)
				i += 3
				continue
			}
		}
		yield(text[i], i, i+1)
		i++
	}
}

// unwrapped removes line breaks, plain or JSON escaped, so wrapped Base64
// still matches.
func unwrapped(text string, yield func(byte, int, int)) {
	for i := 0; i < len(text); {
		switch {
		case text[i] == '\n' || text[i] == '\r':
			i++
		case text[i] == '\\' && i+1 < len(text) && (text[i+1] == 'n' || text[i+1] == 'r'):
			i += 2
		default:
			yield(text[i], i, i+1)
			i++
		}
	}
}

func decode(text string, d decoder) (string, []span) {
	decoded := make([]byte, 0, len(text))
	var source []span
	d(text, func(b byte, start, end int) {
		decoded, source = append(decoded, b), append(source, span{start, end})
	})
	return string(decoded), source
}

// joined is the text that unwrapped yields, without the source ranges. It
// copies whole lines, so text without a secret costs one buffer.
func joined(text string) string {
	out := make([]byte, 0, len(text))
	start := 0
	for i := 0; i < len(text); {
		skip := 0
		switch text[i] {
		case '\n', '\r':
			skip = 1
		case '\\':
			if i+1 < len(text) && (text[i+1] == 'n' || text[i+1] == 'r') {
				skip = 2
			}
		}
		if skip == 0 {
			i++
			continue
		}
		out = append(out, text[start:i]...)
		i += skip
		start = i
	}
	out = append(out, text[start:]...)
	return unsafe.String(unsafe.SliceData(out), len(out))
}

// percentText is the text that percentDecoded yields, without the source ranges.
func percentText(text string) string {
	out := make([]byte, 0, len(text))
	start := 0
	for i := 0; i < len(text); {
		next := strings.IndexByte(text[i:], '%')
		if next < 0 || i+next+2 >= len(text) {
			break
		}
		i += next
		high, low := unhex(text[i+1]), unhex(text[i+2])
		if high < 0 || low < 0 {
			i++
			continue
		}
		out = append(append(out, text[start:i]...), byte(high<<4|low))
		i += 3
		start = i
	}
	out = append(out, text[start:]...)
	return unsafe.String(unsafe.SliceData(out), len(out))
}

func unhex(c byte) int {
	switch {
	case '0' <= c && c <= '9':
		return int(c - '0')
	case 'a' <= c|0x20 && c|0x20 <= 'f':
		return int(c|0x20-'a') + 10
	}
	return -1
}

// holds reports whether any pattern occurs in text.
func (p *patterns) holds(text string) bool {
	for i := 0; i < len(text); i++ {
		if p.may(text, i) && p.match(text[i:]) > 0 {
			return true
		}
	}
	return false
}

func decodedSpans(p *patterns, text string, d decoder, spans []span) []span {
	decoded, source := decode(text, d)
	for _, found := range p.find(decoded, nil) {
		spans = append(spans, span{source[found.start].start, source[found.end-1].end})
	}
	return spans
}

// cleanBytes bounds the text that a snapshot remembers as free of secrets.
const (
	cleanBytes = 16 << 20
	// Short text costs less to scan than to remember.
	minCleanBytes = 256
)

type matchers struct {
	all, base64 patterns
	details     map[string]matchDetail
	log         *redactionLog

	// A request holds the whole history, and only its end is new. clean holds
	// the text and JSON that these patterns did not match. A new set of values
	// makes new matchers, so no entry outlives its patterns.
	mu          sync.Mutex
	text, value map[string]struct{}
	held        int
}

func (m *matchers) isClean(set *map[string]struct{}, key string) bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	_, ok := (*set)[key]
	return ok
}

func (m *matchers) keepClean(set *map[string]struct{}, key string) {
	if len(key) > cleanBytes/4 {
		return
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.held+len(key) > cleanBytes {
		m.text, m.value, m.held = nil, nil, 0
	}
	if *set == nil {
		*set = map[string]struct{}{}
	}
	(*set)[key] = struct{}{}
	m.held += len(key)
}

// Snapshot is the set of known values at one time. The zero value hides nothing.
type Snapshot struct{ matchers *matchers }

// Redact replaces every known secret.
func (s Snapshot) Redact(text string) string {
	result, _ := s.redacted(text, true)
	return result
}

func (s Snapshot) redacted(text string, report bool) (string, bool) {
	if s.matchers == nil {
		return text, false
	}
	remember := len(text) >= minCleanBytes
	if remember && s.matchers.isClean(&s.matchers.text, text) {
		return text, false
	}
	spans := s.spans(text)
	// Keep existing markers, but replace a known value that spans one.
	var markers []int
	for at := 0; ; {
		i := strings.Index(text[at:], Replacement)
		if i < 0 {
			break
		}
		markers = append(markers, at+i)
		at += i + len(Replacement)
	}
	spans = slices.DeleteFunc(spans, func(found span) bool {
		i, exact := slices.BinarySearch(markers, found.start)
		if exact {
			i++
		}
		return i > 0 && found.end <= markers[i-1]+len(Replacement)
	})
	if len(spans) == 0 {
		if remember {
			s.matchers.keepClean(&s.matchers.text, text)
		}
		return text, false
	}
	slices.SortFunc(spans, func(a, b span) int { return cmp.Or(cmp.Compare(a.start, b.start), cmp.Compare(a.end, b.end)) })
	merged := spans[:1]
	for _, next := range spans[1:] {
		if last := &merged[len(merged)-1]; next.start < last.end {
			last.end = max(last.end, next.end)
		} else {
			merged = append(merged, next)
		}
	}
	if report {
		s.reportRedactions(text, merged)
	}
	var result strings.Builder
	cursor := 0
	for _, found := range merged {
		result.WriteString(text[cursor:found.start])
		result.WriteString(Replacement)
		cursor = found.end
	}
	result.WriteString(text[cursor:])
	return result.String(), true
}

// spans returns the source ranges of every known value.
func (s Snapshot) spans(text string) []span {
	spans := s.matchers.all.find(text, nil)
	// The source ranges cost much more than the text, and only a match needs them.
	if strings.Contains(text, "%") && s.matchers.all.holds(percentText(text)) {
		spans = decodedSpans(&s.matchers.all, text, percentDecoded, spans)
	}
	if strings.ContainsAny(text, "\n\r\\") && s.matchers.base64.holds(joined(text)) {
		spans = decodedSpans(&s.matchers.base64, text, unwrapped, spans)
	}
	return spans
}

// partialStart returns the first position where the end of text can be the start
// of a secret that the next chunk completes.
func (s Snapshot) partialStart(text string) int {
	// An escape that the chunk cut in two is not decoded yet.
	cut := len(text)
	for i := max(0, len(text)-2); i < len(text); i++ {
		if text[i] == '%' || text[i] == '\\' && i == len(text)-1 {
			cut = i
			break
		}
	}
	text = text[:cut]
	hold := cut
	check := func(p *patterns, decoded string, source []span) {
		for i := max(0, len(decoded)-p.longest+1); i < len(decoded); i++ {
			if p.first[decoded[i]] && p.begins(decoded[i:]) {
				if source != nil {
					hold = min(hold, source[i].start)
				} else {
					hold = min(hold, i)
				}
				return
			}
		}
	}
	check(&s.matchers.all, text, nil)
	decoded, source := decode(text, percentDecoded)
	check(&s.matchers.all, decoded, source)
	decoded, source = decode(text, unwrapped)
	check(&s.matchers.base64, decoded, source)
	return hold
}

// Stream redacts text that arrives in chunks. It holds back only an end that can
// be the start of a secret.
type Stream struct {
	snapshot Snapshot
	pending  string
}

// Stream returns a new chunk redactor.
func (s Snapshot) Stream() *Stream { return &Stream{snapshot: s} }

// Write returns the text that is safe to send now.
func (s *Stream) Write(chunk string) string {
	if s.snapshot.matchers == nil {
		return chunk
	}
	text := s.pending + chunk
	hold := s.snapshot.partialStart(text)
	// A complete secret must not be cut at the hold position.
	spans := s.snapshot.spans(text)
	for moved := true; moved; {
		moved = false
		for _, found := range spans {
			if found.start < hold && found.end > hold {
				hold, moved = found.start, true
			}
		}
	}
	// Do not cut an existing marker. A short secret can match inside it.
	for at := max(0, hold-len(Replacement)+1); at < hold; at++ {
		if rest := text[at:]; strings.HasPrefix(rest, Replacement) && at+len(Replacement) > hold ||
			len(rest) < len(Replacement) && strings.HasPrefix(Replacement, rest) {
			hold = at
		}
	}
	// Do not cut a character in two.
	for hold > 0 && hold < len(text) && text[hold]&0xc0 == 0x80 {
		hold--
	}
	s.pending = text[hold:]
	return s.snapshot.Redact(text[:hold])
}

// Flush returns the held text at the end of the stream.
func (s *Stream) Flush() string {
	text := s.pending
	s.pending = ""
	return s.snapshot.Redact(text)
}

func (s Snapshot) jsonHolds(value jsontext.Value) bool {
	switch value.Kind() {
	case '"':
		var text string
		if json.Unmarshal(value, &text) != nil {
			return true
		}
		_, found := s.redacted(text, false)
		return found
	case '[':
		var items []jsontext.Value
		return json.Unmarshal(value, &items) != nil || slices.ContainsFunc(items, s.jsonHolds)
	case '{':
		var fields map[string]jsontext.Value
		if json.Unmarshal(value, &fields) != nil {
			return true
		}
		for _, item := range fields {
			if s.jsonHolds(item) {
				return true
			}
		}
	}
	return false
}

// holdsSecret is jsonHolds for a value that returns with each request.
func (s Snapshot) holdsSecret(value jsontext.Value) bool {
	if s.matchers == nil {
		return false
	}
	if s.matchers.isClean(&s.matchers.value, string(value)) {
		return false
	}
	if s.jsonHolds(value) {
		return true
	}
	// The value can change in place later, so the key is a copy.
	s.matchers.keepClean(&s.matchers.value, string(value))
	return false
}

// structural members keep identities and paths that the client needs.
var structural = map[string]bool{}

func init() {
	for _, name := range strings.Fields("jsonrpc id session session_id turn_id owner_turn request_id tool_id " +
		"tool_call_id role kind type status event method provider model route thinking reasoning_effort " +
		"media_type workspace state_dir path") {
		structural[name] = true
	}
}

func (s Snapshot) rewrite(value jsontext.Value, display bool) (any, error) {
	switch value.Kind() {
	case '"':
		var text string
		err := json.Unmarshal(value, &text)
		return s.Redact(text), err
	case '[':
		var items []jsontext.Value
		if err := json.Unmarshal(value, &items); err != nil {
			return nil, err
		}
		result := make([]any, len(items))
		for i, item := range items {
			var err error
			if result[i], err = s.rewrite(item, display); err != nil {
				return nil, err
			}
		}
		return result, nil
	case '{':
		var fields map[string]jsontext.Value
		if err := json.Unmarshal(value, &fields); err != nil {
			return nil, err
		}
		_, media := fields["media_type"]
		_, data := fields["data"]
		result := make(map[string]any, len(fields))
		for name, item := range fields {
			keep := display && (structural[name] || media && data && (name == "data" || name == "source"))
			if keep && item.Kind() == '"' {
				result[name] = item
				continue
			}
			var err error
			if result[name], err = s.rewrite(item, display); err != nil {
				return nil, err
			}
		}
		return result, nil
	}
	return value, nil
}

func (s Snapshot) encode(value jsontext.Value, display bool) (jsontext.Value, error) {
	if s.matchers == nil || len(value) == 0 {
		return value, nil
	}
	result, err := s.rewrite(value, display)
	if err != nil {
		return nil, err
	}
	return protocol.Encode(result)
}

// JSON rewrites text values. Member names and numbers stay.
func (s Snapshot) JSON(value jsontext.Value) (jsontext.Value, error) { return s.encode(value, false) }

// Display rewrites a frame for a client. Identities and paths stay.
func (s Snapshot) Display(value jsontext.Value) (jsontext.Value, error) { return s.encode(value, true) }

// Request returns a redacted copy. The caller's request does not change.
func (s Snapshot) Request(request models.Request) (models.Request, error) {
	var failure error
	rewrite := func(value jsontext.Value) jsontext.Value {
		if !s.holdsSecret(value) {
			return value
		}
		result, err := s.JSON(value)
		failure = cmp.Or(failure, err)
		return result
	}
	request.System = s.Redact(request.System)
	request.Messages = slices.Clone(request.Messages)
	for i := range request.Messages {
		message := &request.Messages[i]
		message.Text = s.Redact(message.Text)
		message.ToolCalls = slices.Clone(message.ToolCalls)
		for j := range message.ToolCalls {
			message.ToolCalls[j].Arguments = rewrite(message.ToolCalls[j].Arguments)
		}
		if len(message.ProviderData) > 0 {
			if data := message.ProviderData; s.holdsSecret(data) {
				result, err := s.replay(data)
				failure = cmp.Or(failure, err)
				message.ProviderData = result
			}
		}
		message.Images = slices.Clone(message.Images)
		for j := range message.Images {
			if source := message.Images[j].Source; source != nil {
				redacted := s.Redact(*source)
				message.Images[j].Source = &redacted
			}
		}
	}
	request.Tools = slices.Clone(request.Tools)
	for i := range request.Tools {
		request.Tools[i].Description = s.Redact(request.Tools[i].Description)
		request.Tools[i].Parameters = rewrite(request.Tools[i].Parameters)
	}
	return request, failure
}

// opaque lists the members of a replayed item that the provider generated and
// checks when the item comes back. A changed one makes it reject the request.
// The empty type is the wrapper object around the items.
var opaque = map[string][]string{
	"":                  {"provider", "model"},
	"reasoning":         {"id", "encrypted_content"},
	"function_call":     {"id", "call_id"},
	"tool_use":          {"id"},
	"thinking":          {"signature"},
	"redacted_thinking": {"data"},
}

// replay redacts provider data and keeps its opaque members.
func (s Snapshot) replay(value jsontext.Value) (jsontext.Value, error) {
	switch value.Kind() {
	case '[':
		var items []jsontext.Value
		if err := json.Unmarshal(value, &items); err != nil {
			return nil, err
		}
		for i, item := range items {
			var err error
			if items[i], err = s.replay(item); err != nil {
				return nil, err
			}
		}
		return protocol.Encode(items)
	case '{':
		var fields map[string]jsontext.Value
		if err := json.Unmarshal(value, &fields); err != nil {
			return nil, err
		}
		var kind string
		if raw := fields["type"]; raw.Kind() == '"' {
			if err := json.Unmarshal(raw, &kind); err != nil {
				return nil, err
			}
		}
		for name, item := range fields {
			if item.Kind() == '"' && (name == "type" || slices.Contains(opaque[kind], name)) {
				continue
			}
			var err error
			if kind == "" && name == "items" {
				fields[name], err = s.replay(item)
			} else {
				fields[name], err = s.JSON(item)
			}
			if err != nil {
				return nil, err
			}
		}
		return protocol.Encode(fields)
	}
	return s.JSON(value)
}

type form struct {
	text   string
	base64 bool
	kind   string
}

// variants returns every text form of one value.
func variants(value string) []form {
	characters := strings.Split(value, "")
	spaced := strings.Join(characters, " ")
	slices.Reverse(characters)
	result := []form{{value, false, "literal"}, {strings.Join(characters, ""), false, "reversed"}, {spaced, false, "spaced"}}
	for _, encoding := range []struct {
		*base64.Encoding
		kind string
	}{{base64.StdEncoding, "base64"}, {base64.RawStdEncoding, "base64-raw"},
		{base64.URLEncoding, "base64url"}, {base64.RawURLEncoding, "base64url-raw"}} {
		result = append(result, form{encoding.EncodeToString([]byte(value)), true, encoding.kind})
	}
	if len(value) < minEncodedBytes {
		return result
	}
	// Inside longer encoded text the value starts at one of three byte offsets.
	// Keep the characters that depend on the value alone.
	for offset := range 3 {
		shifted := append(make([]byte, offset), value...)
		start, end := (offset*8+5)/6, len(shifted)*8/6
		for _, encoding := range []struct {
			*base64.Encoding
			kind string
		}{{base64.RawStdEncoding, "base64-embedded"}, {base64.RawURLEncoding, "base64url-embedded"}} {
			result = append(result, form{encoding.EncodeToString(shifted)[start:end], true, encoding.kind})
		}
	}
	for _, separator := range []string{"", ":", " "} {
		pairs := make([]string, len(value))
		for i := range len(value) {
			pairs[i] = hex.EncodeToString([]byte{value[i]})
		}
		joined := strings.Join(pairs, separator)
		kind := "hex"
		switch separator {
		case ":":
			kind = "hex-colon"
		case " ":
			kind = "hex-spaced"
		}
		result = append(result, form{strings.ToUpper(joined), false, kind + "-upper"}, form{joined, false, kind + "-lower"})
	}
	return result
}

// escaped is the form of text inside a JSON string.
func escaped(text string) (string, error) {
	quoted, err := jsontext.AppendQuote(nil, text)
	if err != nil {
		return "", err
	}
	return string(quoted[1 : len(quoted)-1]), nil
}

func compile(values map[string]bool) (Snapshot, error) {
	return compileWithDiagnostics(values, nil, nil)
}

func compileWithDiagnostics(values map[string]bool, origins map[string]origin, log *redactionLog) (Snapshot, error) {
	all, encoded := map[string]bool{}, map[string]bool{}
	var details map[string]matchDetail
	if log != nil {
		details = map[string]matchDetail{}
	}
	size := 0
	for _, value := range slices.Sorted(maps.Keys(values)) {
		for _, variant := range variants(value) {
			if variant.base64 {
				encoded[variant.text] = true
			}
			// Tool results often hold JSON inside a text field.
			quoted, err := escaped(variant.text)
			if err != nil {
				return Snapshot{}, errRefused
			}
			for _, candidate := range []string{variant.text, quoted} {
				if candidate == "" || all[candidate] {
					continue
				}
				all[candidate] = true
				if details != nil {
					kind := variant.kind
					if candidate != variant.text {
						kind += "+json-escaped"
					}
					details[candidate] = matchDetail{origin: origins[value], form: kind}
				}
				if size += len(candidate); size > maxPatternBytes {
					return Snapshot{}, errRefused
				}
			}
		}
	}
	if len(all) == 0 {
		return Snapshot{}, nil
	}
	return Snapshot{&matchers{all: newPatterns(all), base64: newPatterns(encoded), details: details, log: log}}, nil
}
