// Bounded search in the process. No shell and no project command runs.

package sandbox

import (
	"bytes"
	"encoding/json/v2"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"
	"unsafe"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

// SearchKind selects what a search matches.
type SearchKind string

const (
	SearchFiles        SearchKind = "files"
	SearchText         SearchKind = "text"
	SearchDeclarations SearchKind = "declarations"
)

const (
	searchEntryLimit  = 20_000
	searchOutputLimit = 50 * 1024
	searchDepthLimit  = 64
	maxQueries        = 16
	maxPathPatterns   = 64
	maxContextLines   = 20
	matchPreviewLimit = 500
)

type contextLine struct {
	Line int    `json:"line"`
	Text string `json:"text"`
}

type searchMatch struct {
	Path    string        `json:"path"`
	Line    int           `json:"line,omitzero"`
	Text    *string       `json:"text,omitzero"`
	Context []contextLine `json:"context,omitempty"`
	Range   *[2]int       `json:"range,omitzero"`
}

type searchResults struct {
	Backend           string        `json:"backend"`
	Matching          string        `json:"matching"`
	Outcome           string        `json:"outcome"`
	Matches           []searchMatch `json:"matches"`
	Truncated         bool          `json:"truncated"`
	StopReason        *string       `json:"stop_reason"`
	SkippedFiles      int           `json:"skipped_files"`
	SkippedDenied     int           `json:"skipped_denied"`
	SkippedUnreadable int           `json:"skipped_unreadable"`
	SkippedBinary     int           `json:"skipped_binary"`
	SkippedSymlinks   int           `json:"skipped_symlinks"`
}

var declarationModifiers = []string{"export ", "default ", "pub ", "pub(crate) ", "pub(super) ", "async ", "unsafe "}

var declarationWords = []string{
	"fn ", "struct ", "enum ", "trait ", "type ", "mod ", "const ", "static ", "def ", "class ", "func ",
	"function ", "interface ", "let ", "var ",
}

func declaration(line string) bool {
	line = strings.TrimLeftFunc(line, unicode.IsSpace)
	for _, modifier := range declarationModifiers {
		line = strings.TrimPrefix(line, modifier)
	}
	return slices.ContainsFunc(declarationWords, func(word string) bool { return strings.HasPrefix(line, word) })
}

func hardExcluded(relative string) bool {
	return slices.ContainsFunc(components(relative), func(name string) bool {
		return name == ".git" || name == ".agent-work" || name == "target" || name == "node_modules"
	})
}

// pathPattern is one include or exclusion: a path prefix or a glob.
type pathPattern struct {
	value  string
	prefix []string
	glob   func(string) bool // nil for a prefix
}

func compilePathPattern(value, kind string) (pathPattern, error) {
	relative := !strings.HasPrefix(value, "/") && value != "." && !strings.HasPrefix(value, "./") &&
		!slices.Contains(components(value), "..")
	if value == "" || len(value) > 1024 || strings.ContainsAny(value, "\n\r\x00") || !relative {
		return pathPattern{}, denied(kind + " must be relative path patterns")
	}
	pattern := pathPattern{value: value, prefix: components(value)}
	if strings.ContainsAny(value, "*?[]{}") {
		match, err := policy.NameMatcher(value)
		if err != nil {
			return pathPattern{}, denied("invalid search glob")
		}
		pattern.glob = match
	}
	return pattern, nil
}

func (p pathPattern) matches(relative string) bool {
	if p.glob == nil {
		parts := components(relative)
		return len(parts) >= len(p.prefix) && slices.Equal(parts[:len(p.prefix)], p.prefix)
	}
	if p.glob(lossyUTF8([]byte(relative))) {
		return true
	}
	return !strings.Contains(p.value, "/") && relative != "" && p.glob(lossyUTF8([]byte(filepath.Base(relative))))
}

type searchFilters struct{ include, exclude []pathPattern }

func compileFilters(operation Operation) (searchFilters, error) {
	var out searchFilters
	if len(operation.Include) > maxPathPatterns || len(operation.Exclude) > maxPathPatterns {
		return out, denied("search accepts at most 64 include and exclude patterns")
	}
	compile := func(values []string, kind string) ([]pathPattern, error) {
		patterns := make([]pathPattern, len(values))
		for i, value := range values {
			var err error
			if patterns[i], err = compilePathPattern(value, kind); err != nil {
				return nil, err
			}
		}
		return patterns, nil
	}
	var err error
	if out.include, err = compile(operation.Include, "search includes"); err != nil {
		return out, err
	}
	out.exclude, err = compile(operation.Exclude, "search exclusions")
	return out, err
}

func (f searchFilters) excluded(relative string) bool {
	return hardExcluded(relative) || slices.ContainsFunc(f.exclude, func(p pathPattern) bool { return p.matches(relative) })
}

func (f searchFilters) included(relative string) bool {
	return len(f.include) == 0 || slices.ContainsFunc(f.include, func(p pathPattern) bool { return p.matches(relative) })
}

// lowerRune is the lower case of one rune as Rust gives it.
func lowerRune(out *strings.Builder, r rune) {
	if r == 'İ' {
		out.WriteString("i\u0307")
		return
	}
	out.WriteRune(unicode.ToLower(r))
}

func lowerText(text string) string {
	var out strings.Builder
	for _, r := range text {
		lowerRune(&out, r)
	}
	return out.String()
}

// lowerQuery is lowerText with the final form of sigma at the end of a word.
func lowerQuery(query string) string {
	var out strings.Builder
	runes := []rune(query)
	for i, r := range runes {
		if r == 'Σ' && i > 0 && unicode.IsLetter(runes[i-1]) && (i+1 == len(runes) || !unicode.IsLetter(runes[i+1])) {
			out.WriteRune('ς')
			continue
		}
		lowerRune(&out, r)
	}
	return out.String()
}

// compileMatcher gives the test of one line or path against all queries.
func compileMatcher(operation Operation, queries []string) (func(string) bool, error) {
	var tests []func(string) bool
	for _, query := range queries {
		switch {
		case operation.Regex:
			test, err := compileSearchRegex(query, operation.CaseInsensitive)
			if err != nil {
				return nil, err
			}
			tests = append(tests, test)
		case operation.CaseInsensitive:
			folded := lowerQuery(query)
			tests = append(tests, func(text string) bool { return strings.Contains(lowerText(text), folded) })
		default:
			tests = append(tests, func(text string) bool { return strings.Contains(text, query) })
		}
	}
	return func(text string) bool {
		return slices.ContainsFunc(tests, func(test func(string) bool) bool { return test(text) })
	}, nil
}

func checkSearch(operation Operation, queries []string) error {
	invalid := denied("invalid search query, limit, or exclusions")
	if operation.Limit <= 0 || len(queries) == 0 || len(queries) > maxQueries {
		return invalid
	}
	if operation.Context < 0 || operation.Context > maxContextLines {
		return denied("search context must be between 0 and " + strconv.Itoa(maxContextLines))
	}
	switch operation.SearchKind {
	case SearchFiles, SearchText, SearchDeclarations:
	default:
		return invalid
	}
	listing := operation.SearchKind == SearchFiles && len(queries) == 1 && queries[0] == ""
	for _, query := range queries {
		if query == "" && !listing {
			return denied("search patterns must not be empty")
		}
		if len(query) > 1024 || strings.ContainsAny(query, "\n\r\x00") {
			return invalid
		}
	}
	return nil
}

func matchingLabel(kind SearchKind, regex bool) string {
	switch {
	case kind == SearchDeclarations && regex:
		return "declaration_prefix_heuristic_regex"
	case kind == SearchDeclarations:
		return "declaration_prefix_heuristic"
	case kind == SearchFiles && regex:
		return "regex_path"
	case regex:
		return "regex_line"
	}
	return "literal_substring"
}

func preview(line string) string {
	count := 0
	for index := range line {
		if count == matchPreviewLimit {
			return line[:index] + "... [truncated]"
		}
		count++
	}
	return line
}

// search is the state of one walk.
type search struct {
	profile   *Profile
	operation Operation
	cancelled func() bool
	deny      *policy.DenyMatcher
	base      string
	filters   searchFilters
	find      func(string) bool
	results   searchResults
	entries   int
	size      int
	done      bool
	// literals are the queries of a literal search. A file without any of them
	// has no matching line.
	literals []string
	// queue holds the steps of the next batch.
	queue         []step
	queued, batch int
}

func (s *search) stop(reason string) {
	s.results.StopReason = &reason
	s.done = true
}

func (s *search) push(match searchMatch) error {
	data, err := json.Marshal(match, json.Deterministic(true))
	if err != nil {
		return failed(err.Error())
	}
	if s.size+len(data) > searchOutputLimit {
		s.stop("output_limit")
		return nil
	}
	s.size += len(data)
	s.results.Matches = append(s.results.Matches, match)
	if len(s.results.Matches) == s.operation.Limit {
		s.stop("result_limit")
	}
	return nil
}

// checkEntry applies the path rules to an entry of a walk that follows no link.
func (s *search) checkEntry(path string) (denial bool, err error) {
	if s.deny != nil {
		if _, found := s.deny.Check(path, policy.Read); found {
			return true, nil
		}
	}
	if err := checkPrivateCapture(s.profile, path, false); err != nil {
		return false, err
	}
	below := func(root string) bool { return within(path, root) }
	if s.profile.HostPaths || below(s.profile.Workspace) || slices.ContainsFunc(s.profile.ReadOnlyRoots, below) {
		return false, nil
	}
	return false, denied("path is outside the permitted tool roots")
}

// visit handles one entry. parts counts the names below the base.
func (s *search) visit(path, relative string, parts int) error {
	if s.cancelled() {
		return ErrCancelled
	}
	if s.filters.excluded(relative) {
		return nil
	}
	if parts > searchDepthLimit {
		return s.end("depth_limit")
	}
	info, err := os.Lstat(path)
	if err != nil {
		s.skip(skippedUnreadable)
		return nil
	}
	if info.Mode()&fs.ModeSymlink != 0 {
		s.skip(skippedSymlink)
		return nil
	}
	if !utf8.ValidString(path) {
		return s.fail(denied("search path is not UTF-8"))
	}
	// One denied file does not end the walk, and its text is not read.
	denial, err := s.checkEntry(path)
	if err != nil {
		return s.fail(err)
	}
	if denial {
		s.skip(skippedDenied)
		return nil
	}
	switch {
	case info.IsDir():
		return s.countChildren(path)
	case !info.Mode().IsRegular():
		s.skip(skippedOther)
		return nil
	case !s.filters.included(relative):
		return nil
	case s.operation.SearchKind == SearchFiles:
		if s.find(relative) {
			return s.push(searchMatch{Path: relative})
		}
		return nil
	}
	return s.add(path, relative, info.Size())
}

// countChildren stops before the files of a directory that is too large.
func (s *search) countChildren(path string) error {
	directory, err := os.Open(path)
	if err != nil {
		s.skip(skippedUnreadable)
		return nil
	}
	defer cleanup.Close(directory)
	for {
		names, err := directory.Readdirnames(256)
		for range names {
			if s.entries++; s.entries > searchEntryLimit {
				return s.end("entry_limit")
			}
		}
		if s.cancelled() {
			return ErrCancelled
		}
		if err == io.EOF {
			return nil
		}
		if err != nil {
			s.skip(skippedUnreadable)
			return nil
		}
	}
}

// searchFile reads and matches one file. It changes no state of the search, so
// files can run beside each other.
func (s *search) searchFile(path, relative string) fileResult {
	text, skipped, err := s.load(path)
	if err != nil || skipped != searched {
		return fileResult{skipped: skipped, err: err}
	}
	matches, err := s.searchLines(text, relative)
	return fileResult{matches: matches, err: err}
}

// load reads a regular UTF-8 file. The size does not limit the search.
func (s *search) load(path string) (string, skipKind, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", skippedUnreadable, nil
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return "", skippedUnreadable, nil
	}
	if !info.Mode().IsRegular() {
		return "", skippedOther, nil
	}
	stamp, stamped := contentStampOf(info)
	key, keyErr := filepath.Abs(path)
	cacheable := stamped && keyErr == nil && info.Size() <= cacheFileLimit
	if cacheable {
		if text, ok := searchContent.get(key, stamp, time.Now()); ok {
			CacheHit()
			return text, searched, nil
		}
	}
	const chunk = 64 * 1024
	// One byte more than the size lets the last read report the end.
	data := make([]byte, 0, min(info.Size(), chunk)+1)
	for {
		if s.cancelled() {
			return "", searched, ErrCancelled
		}
		if len(data) == cap(data) {
			// A binary file stops at its first chunk, before the large buffer.
			data = slices.Grow(data, int(max(min(info.Size(), cacheFileLimit)+1-int64(len(data)), chunk)))
		}
		n, err := file.Read(data[len(data):min(cap(data), len(data)+chunk)])
		if bytes.IndexByte(data[len(data):len(data)+n], 0) >= 0 {
			return "", skippedBinary, nil
		}
		data = data[:len(data)+n]
		if err == io.EOF {
			break
		}
		if err != nil {
			return "", skippedUnreadable, nil
		}
	}
	if !utf8.Valid(data) {
		return "", skippedBinary, nil
	}
	// data does not change after this.
	text := unsafe.String(unsafe.SliceData(data), len(data))
	// Text read while the file changed is not stored under the old stamp.
	if after, err := file.Stat(); cacheable && err == nil {
		if current, ok := contentStampOf(after); ok && current == stamp {
			searchContent.put(key, text, stamp, time.Now())
		}
	}
	return text, searched, nil
}

func (s *search) matchingLine(line string) bool {
	return s.find(line) && (s.operation.SearchKind != SearchDeclarations || declaration(line))
}

// searchLines returns the matches of one file, no more than the result can hold.
func (s *search) searchLines(text, relative string) ([]searchMatch, error) {
	if s.literals != nil && !slices.ContainsFunc(s.literals, func(query string) bool { return strings.Contains(text, query) }) {
		return nil, nil
	}
	lines := textLines(text)
	context := s.operation.Context
	var matches []searchMatch
	size := 0
	// A match keeps a copy, not the whole text of its file.
	copied := func(line string) string { return strings.Clone(preview(line)) }
	for index, line := range lines {
		if s.cancelled() {
			return nil, ErrCancelled
		}
		if !s.matchingLine(line) {
			continue
		}
		if s.operation.FilesOnly {
			return []searchMatch{{Path: relative}}, nil
		}
		shown := copied(line)
		match := searchMatch{Path: relative, Line: index + 1, Text: &shown}
		size += len(shown)
		if context > 0 {
			first, last := max(index-context, 0), min(index+context+1, len(lines))
			for other := first; other < last; other++ {
				if other != index {
					match.Context = append(match.Context, contextLine{other + 1, copied(lines[other])})
					size += len(match.Context[len(match.Context)-1].Text)
				}
			}
			match.Range = &[2]int{first + 1, last}
		}
		matches = append(matches, match)
		// The encoded result is longer than its text.
		if len(matches) == s.operation.Limit || size > searchOutputLimit {
			break
		}
	}
	return matches, nil
}

// walk visits the entries of a directory in name order, the directory first.
func (s *search) walk(directory, relative string, parts int, parent *ignoreScope) error {
	entries, readErr := os.ReadDir(directory)
	names := make(map[string]bool, 3)
	for _, entry := range entries {
		switch name := entry.Name(); name {
		case ".ignore", ".gitignore", ".git":
			names[name] = true
		}
	}
	scope := newIgnoreScope(parent, directory, names)
	for _, entry := range entries {
		path, below := join(directory, entry.Name()), entry.Name()
		if relative != "" {
			below = relative + "/" + below
		}
		if scope.ignored(path, entry.IsDir()) || s.filters.excluded(below) {
			continue
		}
		if err := s.visit(path, below, parts+1); err != nil || s.done {
			return err
		}
		if entry.IsDir() {
			if err := s.walk(path, below, parts+1, scope); err != nil || s.done {
				return err
			}
		}
	}
	// A directory that cannot be listed fails the whole search.
	if readErr != nil {
		return s.fail(failed("search traversal failed"))
	}
	return nil
}

func (s *search) run(root string, isDir bool) error {
	if err := s.entriesOf(root, isDir); err != nil {
		return err
	}
	return s.flush()
}

func (s *search) entriesOf(root string, isDir bool) error {
	if !isDir {
		return s.visit(root, filepath.Base(root), 1)
	}
	if err := s.visit(root, "", 0); err != nil || s.done {
		return err
	}
	return s.walk(root, "", 0, nil)
}

// render drops matches until the JSON fits, and then names the outcome.
func (r *searchResults) render() (Output, error) {
	r.Truncated = r.StopReason != nil
	text, err := encodeOrdered(r)
	for err == nil && len(text) > searchOutputLimit && len(r.Matches) > 0 {
		r.Matches = r.Matches[:len(r.Matches)-1]
		reason := "output_limit"
		r.Truncated, r.StopReason = true, &reason
		text, err = encodeOrdered(r)
	}
	if err != nil {
		return Output{}, err
	}
	switch {
	case len(r.Matches) > 0:
		r.Outcome = "matches"
	case r.StopReason != nil:
		r.Outcome = "limited"
	}
	text, err = encodeOrdered(r)
	return Output{Stdout: text, Truncated: r.Truncated}, err
}

// encodeOrdered keeps the field order of the struct.
func encodeOrdered(value any) (string, error) {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return "", failed(err.Error())
	}
	return string(data), nil
}

func runSearch(profile *Profile, operation Operation, cancelled func() bool) (Output, error) {
	if cancelled() {
		return Output{}, ErrCancelled
	}
	queries := operation.Queries
	if len(queries) == 0 {
		queries = []string{operation.Query}
	}
	if err := checkSearch(operation, queries); err != nil {
		return Output{}, err
	}
	filters, err := compileFilters(operation)
	if err != nil {
		return Output{}, err
	}
	find, err := compileMatcher(operation, queries)
	if err != nil {
		return Output{}, err
	}
	root, err := ResolvePath(profile, operation.Path, false)
	if err != nil {
		return Output{}, ioFailure(err)
	}
	deny, err := profile.denyMatcher()
	if err != nil {
		return Output{}, err
	}
	info, statErr := os.Stat(root)
	isDir := statErr == nil && info.IsDir()
	base := root
	if !isDir {
		base = filepath.Dir(root)
	}
	s := &search{
		profile: profile, operation: operation, cancelled: cancelled, deny: deny, base: base,
		filters: filters, find: find,
		results: searchResults{Backend: "builtin", Matching: matchingLabel(operation.SearchKind, operation.Regex), Outcome: "no_match"},
	}
	if !operation.Regex && !operation.CaseInsensitive {
		s.literals = queries
	}
	if statErr != nil {
		return Output{}, failed("search traversal failed")
	}
	if err := s.run(root, isDir); err != nil {
		return Output{}, err
	}
	if cancelled() {
		return Output{}, ErrCancelled
	}
	return s.results.render()
}
