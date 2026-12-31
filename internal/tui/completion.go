package tui

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"unicode"
	"unicode/utf8"
)

const (
	completionMaxHeight    = 8
	completionPage         = 5
	completionMaxFileItems = 256
	completionMaxScan      = 4096
	completionMaxPathBytes = 4096
)

var completionExcludedNames = [...]string{".git", "target", "node_modules"}

// CompletionKind is the leading type column of one completion row.
type CompletionKind uint8

const (
	CompletionKindCommand CompletionKind = iota
	CompletionKindArgument
	CompletionKindSkill
	CompletionKindFileSystem
)

func (k CompletionKind) Label() string {
	switch k {
	case CompletionKindArgument:
		return "Option"
	case CompletionKindSkill:
		return "Skill"
	case CompletionKindFileSystem:
		return "FS"
	default:
		return "Command"
	}
}

func (k CompletionKind) token() Token {
	switch k {
	case CompletionKindSkill:
		return TokenViolet
	case CompletionKindFileSystem:
		return TokenTeal
	default:
		return TokenCyan
	}
}

// CompletionTrigger selects which item families a token asks for.
type CompletionTrigger uint8

const (
	TriggerCombined CompletionTrigger = iota
	TriggerCommand
	TriggerArgument
	TriggerSkill
	TriggerFile
	TriggerPath
)

// CompletionItem is one row in the non-modal completion popup.
type CompletionItem struct {
	Label    string
	Insert   string
	Kind     CompletionKind
	IsSkill  bool
	IsFile   bool
	priority uint8
}

func (item CompletionItem) KindLabel() string {
	if item.Kind == CompletionKindFileSystem {
		if item.IsFile {
			return "File"
		}
		return "Directory"
	}
	return item.Kind.Label()
}

type pathScope uint8

const (
	pathScopeWorkspace pathScope = iota
	pathScopeRoot
	pathScopeParent
	pathScopeHome
	pathScopeFs
)

type completionToken struct {
	Start   int
	Trigger CompletionTrigger
	Query   string
	Scope   *pathScope
}

type fsSnapshot struct {
	revision  uint64
	query     string
	trigger   CompletionTrigger
	scope     *pathScope
	workspace *string
	home      *string
}

func sameScope(left, right *pathScope) bool {
	if left == nil || right == nil {
		return left == nil && right == nil
	}
	return *left == *right
}

// Completion owns completion popup navigation, insertion, and dismissal.
type Completion struct {
	Open             bool
	Trigger          CompletionTrigger
	Query            string
	Matches          []CompletionItem
	Selected         int
	tokenStart       int
	scope            *pathScope
	dismissedText    *string
	goalTemplates    []jsontext.Value
	reasoningEfforts []jsontext.Value
	Partial          bool
	snapshot         *fsSnapshot
}

func (c *Completion) IsOpen() bool       { return c.Open }
func (c *Completion) IsPartial() bool    { return c.Partial }
func (c *Completion) SelectedIndex() int { return c.Selected }

func (c *Completion) Invalidate() { c.snapshot = nil }

func (c *Completion) PopupHeight() int {
	return min(len(c.Matches)+2, completionMaxHeight)
}

func (c *Completion) VisibleWindow() (int, int) {
	rows := c.PopupHeight() - 2
	if rows <= 0 || len(c.Matches) == 0 {
		return 0, 0
	}
	start := c.Selected - (rows - 1)
	if start < 0 {
		start = 0
	}
	end := start + rows
	if end > len(c.Matches) {
		end = len(c.Matches)
	}
	return start, end
}

func copyValues(values []jsontext.Value) []jsontext.Value {
	if len(values) == 0 {
		return nil
	}
	return append([]jsontext.Value(nil), values...)
}

func (c *Completion) Refresh(editor *Editor, allowed bool, skills []SkillSpec) {
	c.RefreshWithWorkspace(editor, allowed, skills, nil)
}

func (c *Completion) RefreshForState(editor *Editor, allowed bool, state *ClientState) {
	c.goalTemplates = copyValues(state.GoalTemplates)
	if efforts, ok := snapshotArray(state.Snapshot["reasoning_efforts"]); ok {
		c.reasoningEfforts = copyValues(efforts)
	} else {
		c.reasoningEfforts = nil
	}
	var workspace *string
	if value, ok := snapshotString(state.Snapshot["workspace"]); ok {
		workspace = &value
	}
	c.RefreshWithWorkspace(editor, allowed, state.Skills, workspace)
}

func (c *Completion) RefreshWithWorkspace(editor *Editor, allowed bool, skills []SkillSpec, workspace *string) {
	var home *string
	if value, ok := os.LookupEnv("HOME"); ok {
		home = &value
	}
	c.RefreshWithHome(editor, allowed, skills, workspace, home)
}

func (c *Completion) RefreshWithHome(editor *Editor, allowed bool, skills []SkillSpec, workspace, home *string) {
	if !allowed {
		c.Open = false
		return
	}
	text := editor.Text()
	if c.dismissedText != nil && *c.dismissedText == text {
		c.Open = false
		return
	}
	c.dismissedText = nil
	cursor := utf8.RuneCountInString(editor.BeforeCursor())
	token := completionTokenAt(text, cursor)
	if token == nil {
		c.Open = false
		return
	}
	if !c.Open || token.Query != c.Query || token.Trigger != c.Trigger || !sameScope(token.Scope, c.scope) {
		c.Selected = 0
	}
	c.tokenStart = token.Start
	c.Query = token.Query
	c.Trigger = token.Trigger
	c.scope = token.Scope
	switch token.Trigger {
	case TriggerFile, TriggerPath:
		identity := fsSnapshot{
			revision: editor.Revision(), query: token.Query, trigger: token.Trigger,
			scope: token.Scope, workspace: workspace, home: home,
		}
		if c.snapshot != nil && c.snapshot.revision == identity.revision && c.snapshot.query == identity.query &&
			c.snapshot.trigger == identity.trigger && sameScope(c.snapshot.scope, identity.scope) &&
			sameOptionalString(c.snapshot.workspace, identity.workspace) &&
			sameOptionalString(c.snapshot.home, identity.home) {
			return
		}
		items, partial, ok := fileCompletionItems(token, workspace, home)
		if !ok {
			c.Matches = nil
			c.snapshot = nil
			c.Open = false
			return
		}
		copyIdentity := identity
		c.snapshot = &copyIdentity
		c.Partial = partial
		c.Matches = items
	case TriggerArgument:
		c.Matches = argumentItems(c.Query, c.goalTemplates, c.reasoningEfforts)
	default:
		c.Matches = RankCompletion(c.Query, c.Trigger, skills)
	}
	if len(c.Matches) == 0 {
		c.Selected = 0
		if token.Trigger == TriggerFile {
			c.Open = true
			return
		}
		if token.Trigger != TriggerCombined {
			c.Open = false
			return
		}
	} else if c.Selected >= len(c.Matches) {
		c.Selected = len(c.Matches) - 1
	}
	c.Open = true
}

func (c *Completion) HandleKey(key Key, editor *Editor) bool {
	if !c.Open {
		return false
	}
	control := key.Ctrl()
	alt := key.Alt()
	switch {
	case key.Code == KeyUp && !alt:
		c.MoveSelection(-1)
	case key.Code == KeyDown && !alt:
		c.MoveSelection(1)
	case key.Code == KeyPageUp && !alt:
		c.MoveSelection(-completionPage)
	case key.Code == KeyPageDown && !alt:
		c.MoveSelection(completionPage)
	case key.Code == KeyTab && !control && !alt:
		c.Accept(editor)
	case key.Code == KeyEsc && !alt:
		c.Dismiss(editor)
	case key.Code == KeyChar && key.Rune == 'r' && control:
		c.Invalidate()
	default:
		return false
	}
	return true
}

func (c *Completion) MoveSelection(delta int) {
	length := len(c.Matches)
	if length == 0 {
		c.Selected = 0
		return
	}
	switch delta {
	case 1:
		c.Selected = (c.Selected + 1) % length
	case -1:
		if c.Selected == 0 {
			c.Selected = length - 1
		} else {
			c.Selected--
		}
	default:
		next := c.Selected + delta
		if next < 0 {
			next = 0
		}
		if next > length-1 {
			next = length - 1
		}
		c.Selected = next
	}
}

func (c *Completion) Accept(editor *Editor) bool {
	if c.Selected < 0 || c.Selected >= len(c.Matches) {
		c.Dismiss(editor)
		return false
	}
	item := c.Matches[c.Selected]
	text := editor.Text()
	cursor := utf8.RuneCountInString(editor.BeforeCursor())
	start := min(c.tokenStart, cursor)
	chars := []rune(text)
	insertion := item.Insert
	suffixStart := cursor
	if (item.Kind == CompletionKindCommand || item.Kind == CompletionKindArgument || item.Kind == CompletionKindSkill) &&
		!strings.HasSuffix(insertion, "=") {
		insertion = strings.TrimRight(insertion, " ")
		separator := rune(0)
		if cursor < len(chars) && unicode.IsSpace(chars[cursor]) {
			separator = chars[cursor]
		}
		if separator != 0 {
			insertion += string(separator)
			suffixStart++
		} else {
			insertion += " "
		}
	}
	editor.ReplaceRange(start, suffixStart, insertion)
	keepDismissed := false
	if item.Kind == CompletionKindCommand || item.Kind == CompletionKindArgument {
		keepDismissed = false
	} else if c.scope != nil && *c.scope == pathScopeRoot &&
		item.Kind == CompletionKindFileSystem && !item.IsFile {
		keepDismissed = false
	} else {
		keepDismissed = true
	}
	if keepDismissed {
		value := editor.Text()
		c.dismissedText = &value
	} else {
		c.dismissedText = nil
	}
	c.Open = false
	return true
}

func (c *Completion) Dismiss(editor *Editor) {
	value := editor.Text()
	c.dismissedText = &value
	c.Open = false
}

func lineBegin(chars []rune, cursor int) int {
	begin := cursor
	for begin > 0 && chars[begin-1] != '\n' {
		begin--
	}
	return begin
}

func completionTokenAt(text string, cursor int) *completionToken {
	chars := []rune(text)
	if cursor > len(chars) {
		return nil
	}
	begin := lineBegin(chars, cursor)
	if token := filesystemToken(chars, cursor, begin); token != nil {
		return token
	}
	if token := argumentToken(chars, cursor); token != nil {
		return token
	}
	if token := absoluteQuotedToken(chars, begin, cursor); token != nil {
		return token
	}
	start := cursor
	for start > 0 && !unicode.IsSpace(chars[start-1]) {
		start--
	}
	if start == cursor {
		return nil
	}
	if token := pathToken(chars, start, cursor); token != nil {
		return token
	}
	return commandToken(chars, start, cursor)
}

func absoluteQuotedToken(chars []rune, begin, cursor int) *completionToken {
	startFound := -1
	for start := cursor - 3; start >= begin; start-- {
		if start < 0 {
			break
		}
		if start+3 <= cursor && (start == 0 || unicode.IsSpace(chars[start-1])) &&
			chars[start] == '@' && chars[start+1] == '"' && chars[start+2] == '/' {
			startFound = start
			break
		}
	}
	if startFound < 0 {
		return nil
	}
	var query strings.Builder
	index := startFound + 3
	for index < cursor {
		switch chars[index] {
		case '"':
			if index+1 != cursor {
				return nil
			}
			index = cursor
			continue
		case '\\':
			index++
			if index >= cursor {
				return nil
			}
			escaped := chars[index]
			if escaped != '\\' && escaped != '"' {
				return nil
			}
			query.WriteRune(escaped)
		default:
			query.WriteRune(chars[index])
		}
		index++
	}
	return makeFileToken(startFound, TriggerFile, pathScopeRoot, query.String())
}

func filesystemToken(chars []rune, cursor, begin int) *completionToken {
	start := begin
	for start < cursor && unicode.IsSpace(chars[start]) {
		start++
	}
	if start+4 > cursor || start+4 > len(chars) ||
		chars[start] != '/' || chars[start+1] != 'f' || chars[start+2] != 's' || chars[start+3] != ' ' {
		return nil
	}
	query := strings.TrimLeftFunc(string(chars[start+4:cursor]), unicode.IsSpace)
	return makeFileToken(start+4, TriggerPath, pathScopeFs, query)
}

func pathToken(chars []rune, start, cursor int) *completionToken {
	token := chars[start:cursor]
	if len(token) == 0 {
		return nil
	}
	if token[0] == '@' {
		scope := pathScopeWorkspace
		offset := 1
		if len(token) > 1 && token[1] == '/' {
			scope, offset = pathScopeRoot, 2
		}
		return makeFileToken(start, TriggerFile, scope, string(token[offset:]))
	}
	if token[0] == '.' && len(token) >= 2 && token[1] == '/' {
		return makeFileToken(start, TriggerPath, pathScopeWorkspace, string(token[2:]))
	}
	if token[0] == '.' && len(token) >= 3 && token[1] == '.' && token[2] == '/' {
		return makeFileToken(start, TriggerPath, pathScopeParent, string(token[3:]))
	}
	if token[0] == '~' && len(token) >= 2 && token[1] == '/' {
		return makeFileToken(start, TriggerPath, pathScopeHome, string(token[2:]))
	}
	return nil
}

func commandToken(chars []rune, start, cursor int) *completionToken {
	if chars[start] != '/' {
		return nil
	}
	lineStart := true
	for index := 0; index < start; index++ {
		if !unicode.IsSpace(chars[index]) {
			lineStart = false
			break
		}
	}
	trigger := TriggerCombined
	queryStart := 1
	if start+1 < cursor && chars[start+1] == '/' {
		trigger = TriggerCommand
		queryStart = 2
	} else if !lineStart {
		trigger = TriggerSkill
	}
	if start+queryStart > cursor {
		return nil
	}
	query := string(chars[start+queryStart : cursor])
	if strings.ContainsFunc(query, unicode.IsSpace) {
		return nil
	}
	return &completionToken{Start: start, Trigger: trigger, Query: query}
}

func makeFileToken(start int, trigger CompletionTrigger, scope pathScope, query string) *completionToken {
	if len(query) > completionMaxPathBytes || strings.ContainsFunc(query, unicode.IsControl) {
		return nil
	}
	scopeCopy := scope
	return &completionToken{Start: start, Trigger: trigger, Query: query, Scope: &scopeCopy}
}

func fileCompletionItems(token *completionToken, workspace, home *string) ([]CompletionItem, bool, bool) {
	if token.Scope == nil {
		return nil, false, false
	}
	scope := *token.Scope
	var base string
	ok := false
	switch scope {
	case pathScopeRoot:
		base, ok = "/", true
	case pathScopeWorkspace, pathScopeFs:
		if workspace != nil {
			base, ok = canonicalDirectory(*workspace)
		}
	case pathScopeParent:
		if workspace != nil {
			var canonical string
			canonical, ok = canonicalDirectory(*workspace)
			if ok {
				parent := filepath.Dir(canonical)
				if parent == canonical {
					ok = false
				} else {
					base = parent
				}
			}
		}
	case pathScopeHome:
		if workspace != nil {
			if _, validWorkspace := canonicalDirectory(*workspace); validWorkspace && home != nil {
				base, ok = canonicalDirectory(*home)
			}
		}
	}
	if !ok {
		return nil, false, false
	}
	if queryEscapes(token.Query) {
		return nil, false, false
	}
	prefix := ""
	switch {
	case token.Trigger == TriggerFile && scope == pathScopeRoot:
		prefix = "@/"
	case token.Trigger == TriggerFile:
		prefix = "@"
	case token.Trigger == TriggerPath && scope == pathScopeWorkspace:
		prefix = "./"
	case token.Trigger == TriggerPath && scope == pathScopeParent:
		prefix = "../"
	case token.Trigger == TriggerPath && scope == pathScopeHome:
		prefix = "~/"
	case token.Trigger == TriggerPath && scope == pathScopeFs:
		prefix = ""
	default:
		return nil, false, false
	}
	items, partial := scanFiles(base, token.Query, prefix)
	return items, partial, true
}

func canonicalDirectory(path string) (string, bool) {
	if path == "" {
		return "", false
	}
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		return "", false
	}
	info, err := os.Stat(canonical)
	if err != nil || !info.IsDir() {
		return "", false
	}
	return canonical, true
}

func queryEscapes(query string) bool {
	if strings.HasPrefix(query, "/") {
		return true
	}
	depth := 0
	for _, component := range strings.Split(query, "/") {
		switch component {
		case "", ".":
		case "..":
			if depth == 0 {
				return true
			}
			depth--
		default:
			depth++
		}
	}
	return false
}

type pathCandidate struct {
	label, insertPath string
	dir               bool
	relevance         uint8
}

func scanFiles(base, query, prefix string) ([]CompletionItem, bool) {
	directoryQuery, leafQuery := splitDirectory(query)
	directory, ok := directoryInBase(base, directoryQuery)
	if !ok {
		return nil, false
	}
	lowerLeaf := strings.ToLower(leafQuery)
	displayPrefix := ""
	if directoryQuery != "" {
		displayPrefix = "./"
	}
	file, err := os.Open(directory)
	if err != nil {
		return nil, false
	}
	entries, readErr := file.ReadDir(completionMaxScan + 1)
	closeQuietly(file)
	if readErr != nil && len(entries) == 0 {
		return nil, false
	}
	partial := len(entries) > completionMaxScan
	if len(entries) > completionMaxScan {
		entries = entries[:completionMaxScan]
	}
	sort.SliceStable(entries, func(i, j int) bool {
		return strings.ToLower(entries[i].Name()) < strings.ToLower(entries[j].Name())
	})
	candidates := make([]pathCandidate, 0, len(entries))
	for _, entry := range entries {
		if candidate, valid := candidateForEntry(entry, directory, directoryQuery, displayPrefix, lowerLeaf); valid {
			candidates = append(candidates, candidate)
		}
	}
	sort.SliceStable(candidates, func(i, j int) bool { return compareCandidates(candidates[i], candidates[j]) })
	if len(candidates) > completionMaxFileItems {
		candidates = candidates[:completionMaxFileItems]
	}
	items := make([]CompletionItem, 0, len(candidates))
	for _, candidate := range candidates {
		items = append(items, completionItemFromCandidate(candidate, prefix))
	}
	return items, partial
}

func candidateForEntry(entry os.DirEntry, directory, directoryQuery, displayPrefix, lowerLeaf string) (pathCandidate, bool) {
	name := entry.Name()
	if !utf8.ValidString(name) || skipFileName(name) {
		return pathCandidate{}, false
	}
	entryType := entry.Type()
	if entryType&os.ModeSymlink != 0 {
		return pathCandidate{}, false
	}
	isDir := entryType.IsDir()
	isFile := entryType.IsRegular()
	if !isDir && !isFile {
		if entryType != 0 {
			return pathCandidate{}, false
		}
		info, err := entry.Info()
		if err != nil || info.Mode()&os.ModeSymlink != 0 {
			return pathCandidate{}, false
		}
		isDir = info.IsDir()
		isFile = info.Mode().IsRegular()
		if !isDir && !isFile {
			return pathCandidate{}, false
		}
	}
	fullPath := filepath.Join(directory, name)
	if len(fullPath) > completionMaxPathBytes {
		return pathCandidate{}, false
	}
	relative := directoryQuery + name
	if len(relative) > completionMaxPathBytes {
		return pathCandidate{}, false
	}
	relevance := uint8(0)
	if lowerLeaf != "" {
		if value, ok := pathRelevance(name, lowerLeaf); ok {
			relevance = value
		} else {
			return pathCandidate{}, false
		}
	}
	suffix := ""
	if isDir {
		suffix = "/"
	}
	return pathCandidate{
		label:      displayPrefix + name + suffix,
		insertPath: relative + suffix,
		dir:        isDir,
		relevance:  relevance,
	}, true
}

func compareCandidates(left, right pathCandidate) bool {
	if left.relevance != right.relevance {
		return left.relevance < right.relevance
	}
	if left.dir != right.dir {
		return left.dir
	}
	leftLower, rightLower := strings.ToLower(left.label), strings.ToLower(right.label)
	if leftLower != rightLower {
		return leftLower < rightLower
	}
	return left.label < right.label
}

func completionItemFromCandidate(candidate pathCandidate, prefix string) CompletionItem {
	insert := ""
	if prefix == "@/" {
		insert = "@" + quotePath("/"+candidate.insertPath)
	} else {
		insert = prefix + quotePath(candidate.insertPath)
	}
	return CompletionItem{
		Label:  candidate.label,
		Insert: insert,
		Kind:   CompletionKindFileSystem,
		IsFile: !candidate.dir,
	}
}

func splitDirectory(query string) (string, string) {
	index := strings.LastIndexByte(query, '/')
	if index < 0 {
		return "", query
	}
	return query[:index+1], query[index+1:]
}

func directoryInBase(base, query string) (string, bool) {
	if strings.HasPrefix(query, "/") {
		return "", false
	}
	path := base
	for _, component := range strings.Split(query, "/") {
		switch component {
		case "", ".":
		case "..":
			if path == base {
				return "", false
			}
			path = filepath.Dir(path)
		default:
			path = filepath.Join(path, component)
			info, err := os.Lstat(path)
			if err != nil || info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
				return "", false
			}
		}
	}
	return path, true
}

func skipFileName(name string) bool {
	if name == "." || name == ".." {
		return true
	}
	if strings.ContainsFunc(name, unicode.IsControl) {
		return true
	}
	for _, excluded := range completionExcludedNames {
		if name == excluded {
			return true
		}
	}
	return false
}

func pathRelevance(label, lowerQuery string) (uint8, bool) {
	lower := strings.ToLower(label)
	if strings.HasPrefix(lower, lowerQuery) {
		return 0, true
	}
	if strings.Contains(lower, lowerQuery) {
		return 1, true
	}
	if _, ok := subsequenceScore(lower, lowerQuery); ok {
		return 2, true
	}
	return 0, false
}

// RankCompletion ranks command and skill candidates for one query.
func RankCompletion(query string, trigger CompletionTrigger, skills []SkillSpec) []CompletionItem {
	var items []CompletionItem
	if trigger != TriggerSkill {
		items = append(items, commandItems(query, trigger)...)
	}
	if trigger != TriggerCommand {
		items = append(items, skillItems(query, skills)...)
	}
	sort.SliceStable(items, func(i, j int) bool {
		if items[i].priority != items[j].priority {
			return items[i].priority < items[j].priority
		}
		return !items[i].IsSkill && items[j].IsSkill
	})
	return items
}

func commandItems(query string, trigger CompletionTrigger) []CompletionItem {
	lower := strings.ToLower(query)
	slashQuery := "/" + lower
	var ranked []*CommandSpec
	for _, name := range FilterSuggestions(slashQuery, CommandContextChat) {
		spec := CommandSpecFor(name)
		if spec == nil {
			continue
		}
		duplicate := false
		for _, known := range ranked {
			if known.Name == spec.Name {
				duplicate = true
				break
			}
		}
		if !duplicate {
			ranked = append(ranked, spec)
		}
	}
	type scoredSpec struct {
		score [2]int
		spec  *CommandSpec
	}
	var fuzzy []scoredSpec
	for index := range CommandSpecs {
		spec := &CommandSpecs[index]
		known := false
		for _, item := range ranked {
			if item.Name == spec.Name {
				known = true
				break
			}
		}
		if known {
			continue
		}
		haystack := strings.ToLower(spec.Name + " " + spec.Description)
		if score, ok := subsequenceScore(haystack, lower); ok {
			fuzzy = append(fuzzy, scoredSpec{score, spec})
		}
	}
	sort.SliceStable(fuzzy, func(i, j int) bool { return slices.Compare(fuzzy[i].score[:], fuzzy[j].score[:]) < 0 })
	for _, item := range fuzzy {
		ranked = append(ranked, item.spec)
	}
	items := make([]CompletionItem, 0, len(ranked))
	for _, spec := range ranked {
		name := strings.TrimPrefix(spec.Name, "/")
		insert := spec.Name
		if trigger == TriggerCommand {
			insert = "/" + spec.Name
		}
		if trigger == TriggerCombined && len(strings.Fields(spec.Usage)) > 1 {
			insert += " "
		}
		nameLower := strings.ToLower(name)
		priority := nameTier(nameLower, lower)
		for _, alias := range spec.Aliases {
			candidate := nameTier(strings.TrimLeft(alias, "/"), lower)
			if candidate < priority {
				priority = candidate
			}
		}
		items = append(items, CompletionItem{
			Label: name, Insert: insert, Kind: CompletionKindCommand, priority: priority,
		})
	}
	return items
}

func skillItems(query string, skills []SkillSpec) []CompletionItem {
	lower := strings.ToLower(query)
	type scoredSkill struct {
		score [2]int
		skill SkillSpec
	}
	var prefix []SkillSpec
	var fuzzy []scoredSkill
	for _, skill := range skills {
		haystack := strings.ToLower("skill:" + skill.Name + " " + skill.Description)
		if strings.HasPrefix(haystack, lower) {
			prefix = append(prefix, skill)
		} else if score, ok := subsequenceScore(haystack, lower); ok {
			fuzzy = append(fuzzy, scoredSkill{score, skill})
		}
	}
	sort.SliceStable(fuzzy, func(i, j int) bool { return slices.Compare(fuzzy[i].score[:], fuzzy[j].score[:]) < 0 })
	ordered := append([]SkillSpec(nil), prefix...)
	for _, item := range fuzzy {
		ordered = append(ordered, item.skill)
	}
	items := make([]CompletionItem, 0, len(ordered))
	for _, skill := range ordered {
		name := strings.ToLower(skill.Name)
		priority := min(nameTier(name, lower), nameTier("skill:"+name, lower))
		items = append(items, CompletionItem{
			Label: "skill:" + skill.Name, Insert: "/skill:" + skill.Name,
			Kind: CompletionKindSkill, IsSkill: true, priority: priority,
		})
	}
	return items
}

func nameTier(name, query string) uint8 {
	if query == "" || name == query {
		return 0
	}
	if strings.HasPrefix(name, query) {
		return 1
	}
	for _, word := range strings.FieldsFunc(name, func(character rune) bool {
		return strings.ContainsRune("-_:. ", character)
	}) {
		if word != "" && strings.HasPrefix(word, query) {
			return 2
		}
	}
	return 3
}

// subsequenceScore is the gap score and the start of the first match. A lower
// pair ranks first.
func subsequenceScore(haystack, needle string) ([2]int, bool) {
	needleRunes := []rune(needle)
	if len(needleRunes) == 0 {
		return [2]int{}, true
	}
	needleIndex := 0
	first := -1
	for index, character := range []rune(haystack) {
		if character == needleRunes[needleIndex] {
			if first < 0 {
				first = index
			}
			needleIndex++
			if needleIndex == len(needleRunes) {
				start := first
				if start < 0 {
					start = 0
				}
				span := index - start + 1
				return [2]int{start + span - len(needleRunes), start}, true
			}
		}
	}
	return [2]int{}, false
}

// PopupRect places the popup above the composer, or below when no room exists.
func PopupRect(area, composer Rect, height int) Rect {
	if height > area.Height {
		height = area.Height
	}
	width := min(composer.Width, area.Width)
	areaRight := area.X + area.Width
	areaBottom := area.Y + area.Height
	composerBottom := composer.Y + composer.Height
	x := min(composer.X, areaRight-width)
	y := 0
	if composer.Y >= height {
		y = composer.Y - height
	} else if composerBottom+height <= areaBottom {
		y = composerBottom
	} else {
		y = areaBottom - height
	}
	y = min(y, areaBottom-height)
	return Rect{X: x, Y: y, Width: width, Height: height}
}

func completionTitle(trigger CompletionTrigger) string {
	switch trigger {
	case TriggerCommand:
		return "Commands"
	case TriggerArgument:
		return "Options"
	case TriggerCombined:
		return "Commands & skills"
	case TriggerSkill:
		return "Skills"
	default:
		return "Files"
	}
}

// ellipsizeDisplay clips display text to a cell budget with an ellipsis.
func ellipsizeDisplay(text string, width int, ascii bool) string {
	if width < 1 {
		width = 1
	}
	text = Sanitize(text)
	if DisplayWidth(text) <= width {
		return text
	}
	ellipsis := "…"
	if width == 1 && ascii {
		ellipsis = "."
	} else if width > 1 && ascii {
		ellipsis = "..."
	}
	budget := width - DisplayWidth(ellipsis)
	if budget < 0 {
		budget = 0
	}
	var out strings.Builder
	used := 0
	g := newGraphemes(text)
	for g.Next() {
		cluster := g.Str()
		if cluster == "\n" {
			break
		}
		clusterWidth := g.Width()
		if cluster == "\t" {
			clusterWidth = 4 - used%4
			cluster = strings.Repeat(" ", clusterWidth)
		}
		if used+clusterWidth > budget {
			break
		}
		out.WriteString(cluster)
		used += clusterWidth
	}
	out.WriteString(ellipsis)
	return out.String()
}
