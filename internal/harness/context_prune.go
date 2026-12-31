// Tool-result pruning for the provider view. The journal stays intact.
package harness

import (
	"encoding/json/jsontext"
	"fmt"
	"strconv"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/models"
)

// Limits of the pruning pass.
const (
	DefaultResultBudgetBytes  = 65_536
	DefaultResultExcerptBytes = 128
	MinResultBudgetBytes      = 4_096
	MaxResultBudgetBytes      = 16 << 20
	MaxResultExcerptBytes     = 4_096
	DefaultErrorBudgetBytes   = 32_768
	DefaultErrorExcerptBytes  = 3_072
	MinFailureBytes           = 512
	DefaultKeepRecent         = 8
	DefaultKeepRecentGroups   = 10
	DefaultMinSavingChars     = 32_000
	DefaultBashMaxChars       = 8_192
	DefaultBashHeadChars      = 4_096
	DefaultBashTailChars      = 1_024
)

const (
	postReductionPercent = 75
	pruneNameLimit       = 64
	pruneToolRole        = "tool"
	pruneAssistantRole   = "assistant"
)

// PrunePolicy configures one pruning pass.
type PrunePolicy struct {
	KeepRecent         int
	KeepRecentGroups   int
	MinSavingChars     int
	Pressure           bool
	ResultBudgetBytes  int
	ResultExcerptBytes int
	ErrorBudgetBytes   int
	ErrorExcerptBytes  int
	BashMaxChars       int
	BashHeadChars      int
	BashTailChars      int
}

// DefaultPrunePolicy returns the reference defaults.
func DefaultPrunePolicy() PrunePolicy {
	return PrunePolicy{
		KeepRecent:         DefaultKeepRecent,
		KeepRecentGroups:   DefaultKeepRecentGroups,
		MinSavingChars:     DefaultMinSavingChars,
		ResultBudgetBytes:  DefaultResultBudgetBytes,
		ResultExcerptBytes: DefaultResultExcerptBytes,
		ErrorBudgetBytes:   DefaultErrorBudgetBytes,
		ErrorExcerptBytes:  DefaultErrorExcerptBytes,
		BashMaxChars:       DefaultBashMaxChars,
		BashHeadChars:      DefaultBashHeadChars,
		BashTailChars:      DefaultBashTailChars,
	}
}

// PrunePolicyFromStaleToolChars is the explicit per-bash-result ceiling.
func PrunePolicyFromStaleToolChars(limit int) PrunePolicy {
	policy := DefaultPrunePolicy()
	policy.MinSavingChars = 0
	policy.BashMaxChars = limit
	policy.BashHeadChars = max(limit/2, 1)
	policy.BashTailChars = max(limit/8, 1)
	return policy
}

// PrunePolicyFromConfig converts configured context prune settings.
func PrunePolicyFromConfig(enabled bool, maxChars int) (PrunePolicy, bool) {
	if !enabled {
		return PrunePolicy{}, false
	}
	policy := DefaultPrunePolicy()
	if maxChars != 4096 {
		limit := min(max(maxChars, MinResultBudgetBytes), MaxResultBudgetBytes)
		policy.BashMaxChars = limit
		policy.BashHeadChars = max(limit/2, 1)
		policy.BashTailChars = max(limit/8, 1)
	}
	return policy, true
}

func (p PrunePolicy) excerptCap() int {
	return min(max(p.ResultExcerptBytes, 1), MaxResultExcerptBytes)
}

type pruneDecision struct {
	text           string
	saved          int
	budgetRequired bool
}

type prunePathEvent struct {
	index int
	kind  string
	span  string
}

type evidenceDimension int

const (
	dimensionSource evidenceDimension = iota
	dimensionConfiguration
	dimensionDependency
	dimensionEnvironment
)

func (d evidenceDimension) String() string {
	switch d {
	case dimensionSource:
		return "source"
	case dimensionConfiguration:
		return "configuration"
	case dimensionDependency:
		return "dependency"
	}
	return "environment"
}

type pruneChangeEvent struct {
	index     int
	dimension evidenceDimension
	path      *string
}

// PruneShared reduces a shared message slice and returns saved characters.
func PruneShared(messages []models.Message, policy PrunePolicy) int {
	decisions := decidePrune(messages, policy)
	if len(decisions) == 0 {
		return 0
	}
	return applyPrune(messages, decisions)
}

func applyPrune(messages []models.Message, decisions map[int]pruneDecision) int {
	saved := 0
	for index, decision := range decisions {
		if index >= 0 && index < len(messages) {
			saved += decision.saved
			messages[index].Text = decision.text
		}
	}
	return saved
}

func toolArguments(call models.ToolCall) object {
	parsed, _ := parseObject(call.Arguments)
	return parsed
}

func indexPrunePaths(index int, call models.ToolCall, byPath map[string][]prunePathEvent, changes *[]pruneChangeEvent) {
	for _, path := range callPaths(call) {
		byPath[path] = append(byPath[path], prunePathEvent{index: index, kind: call.Name, span: readSpan(call)})
		if call.Name == "edit" || call.Name == "write" {
			value := path
			*changes = append(*changes, pruneChangeEvent{index: index, dimension: pathDimension(path), path: &value})
		}
	}
}

func indexPruneCommand(index int, call models.ToolCall, byPath map[string][]prunePathEvent, changes *[]pruneChangeEvent) {
	arguments := toolArguments(call)
	command, ok := objectString(arguments, "command")
	if !ok {
		return
	}
	dimension, path, ok := commandChange(command)
	if !ok {
		return
	}
	if path != nil {
		byPath[*path] = append(byPath[*path], prunePathEvent{index: index, kind: "bash", span: ""})
	}
	*changes = append(*changes, pruneChangeEvent{index: index, dimension: dimension, path: path})
}

func indexPruneEvents(messages []models.Message, calls map[string]models.ToolCall) (map[string][]prunePathEvent, *int, []pruneChangeEvent) {
	byPath := map[string][]prunePathEvent{}
	var lastTodo *int
	changes := []pruneChangeEvent{}
	for index, message := range messages {
		if message.Role != pruneToolRole {
			continue
		}
		call, ok := callFor(message, calls)
		if !ok {
			continue
		}
		switch call.Name {
		case "read", "edit", "write":
			indexPrunePaths(index, call, byPath, &changes)
		case "bash", "shell":
			indexPruneCommand(index, call, byPath, &changes)
		case "todo":
			value := index
			lastTodo = &value
		}
	}
	return byPath, lastTodo, changes
}

func duplicatePruneResults(messages []models.Message, calls map[string]models.ToolCall) map[int]int {
	newest := map[string]int{}
	duplicates := map[int]int{}
	for index := len(messages) - 1; index >= 0; index-- {
		message := messages[index]
		if message.Role != pruneToolRole || message.IsError {
			continue
		}
		if _, ok := callFor(message, calls); !ok {
			continue
		}
		text, ok := plainBody(message)
		if !ok {
			continue
		}
		key := evidenceDigest(text)
		if newer, ok := newest[key]; ok {
			duplicates[index] = newer
		} else {
			newest[key] = index
		}
	}
	return duplicates
}

func laterAffectingChange(index int, call models.ToolCall, path *string, changes []pruneChangeEvent) (evidenceDimension, bool) {
	for _, change := range changes {
		if change.index <= index {
			continue
		}
		affects := true
		if path != nil && (call.Name == "read" || call.Name == "edit" || call.Name == "write") {
			if change.path != nil {
				affects = false
			} else {
				affects = change.dimension == dimensionEnvironment || change.dimension == pathDimension(*path)
			}
		}
		if affects {
			return change.dimension, true
		}
	}
	return dimensionSource, false
}

func toolBoundary(messages []models.Message, policy PrunePolicy, protectedFrom int) int {
	if policy.KeepRecentGroups == 0 {
		return protectedFrom
	}
	groups := 0
	for index := len(messages) - 1; index >= 0; index-- {
		if len(messages[index].ToolCalls) == 0 {
			continue
		}
		groups++
		if groups == policy.KeepRecentGroups {
			return min(index, protectedFrom)
		}
	}
	return protectedFrom
}

type pruneEvidence struct {
	byPath    map[string][]prunePathEvent
	lastTodo  *int
	changes   []pruneChangeEvent
	duplicate bool
}

func currentReplacement(message models.Message, call models.ToolCall, index int, text string, evidence pruneEvidence, policy PrunePolicy) (string, bool) {
	if !message.IsError {
		var path *string
		if call.Name == "read" || call.Name == "edit" || call.Name == "write" {
			if value, ok := cleanPath(call); ok {
				path = &value
			}
		}
		if dimension, stale := laterAffectingChange(index, call, path, evidence.changes); stale {
			return staleResultMarker(message, call.Name, text, dimension), true
		}
		if evidence.duplicate {
			return duplicateResultMarker(message, call.Name, text, false), true
		}
	} else {
		switch call.Name {
		case "bash", "shell", "code_search", "code_overview", "ast_search", "grep", "glob":
			return "", false
		}
	}
	return replacementFor(message, call, index, text, evidence.byPath, evidence.lastTodo, policy)
}

func decidePrune(messages []models.Message, policy PrunePolicy) map[int]pruneDecision {
	calls := collectCalls(messages)
	byPath, lastTodo, changes := indexPruneEvents(messages, calls)
	duplicates := duplicatePruneResults(messages, calls)
	complete := completeToolResults(messages)
	protectedFrom := max(len(messages)-policy.KeepRecent, 0)
	toolProtectedFrom := toolBoundary(messages, policy, protectedFrom)

	decisions := map[int]pruneDecision{}
	limit := min(protectedFrom, len(messages))
	for index := limit - 1; index >= 0; index-- {
		message := messages[index]
		if valuePresent(message.ProviderData) || index >= toolProtectedFrom {
			continue
		}
		if message.Role != pruneToolRole || !complete[index] {
			continue
		}
		call, ok := callFor(message, calls)
		if !ok {
			continue
		}
		text, ok := plainBody(message)
		if !ok {
			continue
		}
		replacement, ok := currentReplacement(message, call, index, text, pruneEvidence{
			byPath: byPath, lastTodo: lastTodo, changes: changes, duplicate: duplicates[index] > index,
		}, policy)
		if !ok || replacement == text {
			continue
		}
		decisions[index] = pruneDecision{text: replacement, saved: max(len(text)-len(replacement), 0)}
	}
	decideHistoricalErrors(messages, calls, toolProtectedFrom, policy, decisions, complete)
	decideHistoricalResults(messages, calls, toolProtectedFrom, policy, decisions, complete)
	saved := 0
	required := false
	for _, decision := range decisions {
		saved += decision.saved
		required = required || decision.budgetRequired
	}
	if saved < policy.MinSavingChars && (!policy.Pressure || !required) {
		return map[int]pruneDecision{}
	}
	return decisions
}

func staleResultMarker(message models.Message, name, text string, dimension evidenceDimension) string {
	name = markerLabel(name, 64)
	reference := evidenceReference(text)
	marker := "[pruned: old " + pruneDebugQuote(name) + " result, " + strconv.Itoa(len(text)) +
		" bytes; status unchanged; stale after a " + dimension.String() + " change later]"
	marker += evidenceNote(reference, message, text)
	return marker
}

func decideHistoricalErrors(messages []models.Message, calls map[string]models.ToolCall, protectedFrom int, policy PrunePolicy, decisions map[int]pruneDecision, complete []bool) {
	if policy.ErrorBudgetBytes == 0 || policy.ErrorExcerptBytes < MinFailureBytes {
		return
	}
	type failure struct {
		index int
		name  string
		text  string
	}
	failures := []failure{}
	totalBytes := 0
	for index := min(protectedFrom, len(messages)) - 1; index >= 0; index-- {
		message := messages[index]
		if message.Role != pruneToolRole || !message.IsError || !complete[index] {
			continue
		}
		if _, exists := decisions[index]; exists {
			continue
		}
		call, ok := callFor(message, calls)
		if !ok {
			continue
		}
		text, ok := plainBody(message)
		if !ok {
			continue
		}
		totalBytes += len(text)
		failures = append(failures, failure{index, call.Name, text})
	}
	if totalBytes <= policy.ErrorBudgetBytes {
		return
	}
	remaining := policy.ErrorBudgetBytes * postReductionPercent / 100
	for position, item := range failures {
		share := remaining / (len(failures) - position)
		target := max(min(policy.ErrorExcerptBytes, share), MinFailureBytes)
		replacement := failureExcerpt(messages[item.index], item.name, item.text, target)
		if len(replacement) >= len(item.text) {
			remaining = max(remaining-len(item.text), 0)
			continue
		}
		decisions[item.index] = pruneDecision{text: replacement, saved: len(item.text) - len(replacement), budgetRequired: true}
		remaining = max(remaining-len(replacement), 0)
	}
}

func decideHistoricalResults(messages []models.Message, calls map[string]models.ToolCall, protectedFrom int, policy PrunePolicy, decisions map[int]pruneDecision, complete []bool) {
	if policy.ResultBudgetBytes == 0 {
		return
	}
	retained := 0
	type candidate struct {
		index int
		name  string
		text  string
	}
	candidates := []candidate{}
	for index := min(protectedFrom, len(messages)) - 1; index >= 0; index-- {
		message := messages[index]
		if message.Role != pruneToolRole || message.IsError || !complete[index] {
			continue
		}
		call, ok := callFor(message, calls)
		if !ok {
			continue
		}
		text, ok := plainBody(message)
		if !ok {
			continue
		}
		if decision, exists := decisions[index]; exists {
			retained += len(decision.text)
			continue
		}
		candidates = append(candidates, candidate{index, call.Name, text})
	}
	total := retained
	for _, item := range candidates {
		total += len(item.text)
	}
	if total <= policy.ResultBudgetBytes {
		return
	}
	target := policy.ResultBudgetBytes * postReductionPercent / 100
	for _, item := range candidates {
		if retained+len(item.text) <= target {
			retained += len(item.text)
			continue
		}
		replacement := resultMarker(messages[item.index], item.name, item.text, policy.excerptCap())
		if len(replacement) >= len(item.text) {
			retained += len(item.text)
			continue
		}
		retained += len(replacement)
		decisions[item.index] = pruneDecision{text: replacement, saved: len(item.text) - len(replacement), budgetRequired: true}
	}
}

func replacementFor(message models.Message, call models.ToolCall, index int, text string, byPath map[string][]prunePathEvent, lastTodo *int, policy PrunePolicy) (string, bool) {
	switch call.Name {
	case "read":
		path, ok := cleanPath(call)
		if !ok {
			return "", false
		}
		later, ok := laterEvent(byPath[path], index, readSpan(call), true)
		if !ok {
			return "", false
		}
		display := markerLabel(path, 200)
		dimension := pathDimension(path)
		changed := later == "the file was changed later"
		if dimension == dimensionSource && !changed {
			return "[pruned: this read of " + display + " is out of date; " + later + "]", true
		}
		marker := "[pruned: this read of " + display + " is stale after a " + dimension.String() + " change; " + later + "]"
		marker += evidenceNote(evidenceReference(text), message, text)
		return marker, true
	case "edit":
		path, ok := cleanPath(call)
		if !ok {
			return "", false
		}
		later, ok := laterEvent(byPath[path], index, "", false)
		if !ok {
			return "", false
		}
		display := markerLabel(path, 200)
		dimension := pathDimension(path)
		changed := later == "the file was changed later"
		if dimension == dimensionSource && !changed {
			return "[pruned: this edit result for " + display + " is out of date; " + later + "]", true
		}
		marker := "[pruned: this edit result for " + display + " is stale after a " + dimension.String() + " change; " + later + "]"
		marker += evidenceNote(evidenceReference(text), message, text)
		return marker, true
	case "todo":
		if lastTodo != nil && *lastTodo > index {
			return "[pruned: a later todo result replaces this one]", true
		}
		return "", false
	case "bash", "shell":
		if len(text) > policy.BashMaxChars {
			return truncateMiddle(message, text, policy.BashHeadChars, policy.BashTailChars), true
		}
		return "", false
	case "code_search", "code_overview", "ast_search", "grep", "glob":
		return "[pruned: old search output; repeat this read-only search]", true
	}
	return "", false
}

func laterEvent(events []prunePathEvent, index int, span string, isRead bool) (string, bool) {
	for _, event := range events {
		if event.index <= index {
			continue
		}
		if event.kind != "read" {
			return "the file was changed later", true
		}
		if isRead && event.span == span {
			return "the file was read again later", true
		}
		if !isRead {
			return "the file was read again later", true
		}
	}
	return "", false
}

func collectCalls(messages []models.Message) map[string]models.ToolCall {
	calls := map[string]models.ToolCall{}
	for _, message := range messages {
		if message.Role != pruneAssistantRole {
			continue
		}
		for _, call := range message.ToolCalls {
			if call.ID != "" {
				calls[call.ID] = call
			}
		}
	}
	return calls
}

func callFor(message models.Message, calls map[string]models.ToolCall) (models.ToolCall, bool) {
	if message.ToolCallID == nil {
		return models.ToolCall{}, false
	}
	call, ok := calls[*message.ToolCallID]
	return call, ok
}

func plainBody(message models.Message) (string, bool) {
	if valuePresent(message.ProviderData) || len(message.Images) != 0 {
		return "", false
	}
	text := message.Text
	if text == "" || alreadyPruned(text) {
		return "", false
	}
	return text, true
}

func alreadyPruned(text string) bool {
	return strings.HasPrefix(text, "[pruned:") ||
		strings.HasPrefix(text, "[historical ") ||
		hasPruneMarker(text)
}

func pathDimension(path string) evidenceDimension {
	lower := asciiLower(path)
	name := lower
	if index := strings.LastIndexByte(lower, '/'); index >= 0 {
		name = lower[index+1:]
	}
	switch name {
	case "cargo.toml", "cargo.lock", "package.json", "package-lock.json", "pnpm-lock.yaml",
		"yarn.lock", "go.mod", "go.sum", "pyproject.toml", "poetry.lock", "requirements.txt",
		"gemfile", "gemfile.lock", "pom.xml", "build.gradle", "build.gradle.kts":
		return dimensionDependency
	}
	if strings.HasSuffix(name, ".lock") || strings.HasPrefix(name, "requirements") {
		return dimensionDependency
	}
	if name == ".env" || strings.HasPrefix(name, ".env.") || name == ".envrc" || strings.HasPrefix(lower, "env/") {
		return dimensionEnvironment
	}
	if strings.Contains(name, "config") || strings.Contains(name, "setting") ||
		strings.HasPrefix(lower, "config/") || strings.HasPrefix(lower, ".config/") ||
		strings.HasSuffix(name, ".toml") || strings.HasSuffix(name, ".yaml") ||
		strings.HasSuffix(name, ".yml") || strings.HasSuffix(name, ".ini") ||
		strings.HasSuffix(name, ".cfg") || strings.HasSuffix(name, ".conf") {
		return dimensionConfiguration
	}
	return dimensionSource
}

func startsWithAny(command string, prefixes []string) bool {
	for _, prefix := range prefixes {
		if strings.HasPrefix(command, prefix) {
			return true
		}
	}
	return false
}

func setsEnvironment(command string) bool {
	if startsWithAny(command, []string{"export ", "unset ", "cd ", "source ", ". ", "env "}) {
		return true
	}
	fields := strings.Fields(command)
	if len(fields) == 0 {
		return false
	}
	name, _, ok := strings.Cut(fields[0], "=")
	if !ok || name == "" {
		return false
	}
	for index := 0; index < len(name); index++ {
		b := name[index]
		if !isASCIIAlnum(b) && b != '_' {
			return false
		}
	}
	return true
}

func prefixDimension(command string) (evidenceDimension, bool) {
	dependency := []string{
		"cargo add", "cargo remove", "cargo update", "cargo fetch",
		"npm install", "npm ci", "npm uninstall", "pnpm install", "pnpm add",
		"yarn add", "yarn install", "pip install", "poetry add", "uv add",
		"go get", "bundle add", "bundle install",
	}
	configuration := []string{"git config", "spore config", "npm config", "cargo config"}
	source := []string{"cargo fmt", "rustfmt", "gofmt", "prettier", "black ", "eslint --fix"}
	for _, group := range []struct {
		prefixes  []string
		dimension evidenceDimension
	}{
		{dependency, dimensionDependency},
		{configuration, dimensionConfiguration},
		{source, dimensionSource},
	} {
		if startsWithAny(command, group.prefixes) {
			return group.dimension, true
		}
	}
	return dimensionSource, false
}

func commandChange(command string) (evidenceDimension, *string, bool) {
	for _, raw := range strings.FieldsFunc(command, func(r rune) bool {
		return r == ';' || r == '&' || r == '|' || r == '\n'
	}) {
		segment := strings.TrimSpace(raw)
		if segment == "" {
			continue
		}
		lower := asciiLower(segment)
		if setsEnvironment(lower) {
			return dimensionEnvironment, nil, true
		}
		if dimension, ok := prefixDimension(lower); ok {
			return dimension, nil, true
		}
		if dimension, path, ok := commandPathChange(segment, lower); ok {
			return dimension, path, true
		}
	}
	return dimensionSource, nil, false
}

func commandPathChange(segment, lower string) (evidenceDimension, *string, bool) {
	cleanTarget := func(value string) string {
		return strings.Trim(value, "'\"")
	}
	if index := strings.IndexByte(segment, '>'); index >= 0 {
		rest := strings.TrimLeft(segment[index+1:], ">")
		fields := strings.Fields(rest)
		if len(fields) == 0 {
			return dimensionSource, nil, false
		}
		target := cleanTarget(fields[0])
		dimension, ok := commandTargetDimension(target)
		if !ok {
			return dimensionSource, nil, false
		}
		return dimension, normalizePath(target), true
	}
	for _, prefix := range []string{"sed -i", "cp ", "mv ", "rm ", "touch ", "tee "} {
		if strings.HasPrefix(lower, prefix) {
			rest := segment[len(prefix):]
			fields := strings.Fields(rest)
			if len(fields) == 0 {
				return dimensionSource, nil, false
			}
			target := cleanTarget(fields[len(fields)-1])
			dimension, ok := commandTargetDimension(target)
			if !ok {
				return dimensionSource, nil, false
			}
			return dimension, normalizePath(target), true
		}
	}
	return dimensionSource, nil, false
}

func commandTargetDimension(target string) (evidenceDimension, bool) {
	if target == "" || strings.HasPrefix(target, "&") || strings.HasPrefix(target, "/dev/") ||
		strings.HasPrefix(target, "/tmp/") || strings.HasPrefix(target, "/var/tmp/") {
		return dimensionSource, false
	}
	return pathDimension(target), true
}

func normalizePath(path string) *string {
	if path == "" {
		return nil
	}
	parts := []string{}
	for _, part := range strings.Split(path, "/") {
		switch part {
		case "", ".":
		case "..":
			if len(parts) > 0 {
				parts = parts[:len(parts)-1]
			}
		default:
			parts = append(parts, part)
		}
	}
	value := strings.Join(parts, "/")
	return &value
}

func cleanPath(call models.ToolCall) (string, bool) {
	arguments := toolArguments(call)
	path, ok := objectString(arguments, "path")
	if !ok {
		return "", false
	}
	normalized := normalizePath(path)
	if normalized == nil {
		return "", false
	}
	return *normalized, true
}

func callPaths(call models.ToolCall) []string {
	if path, ok := cleanPath(call); ok {
		return []string{path}
	}
	arguments := toolArguments(call)
	raw, ok := objectArray(arguments, "files")
	if !ok {
		return []string{}
	}
	paths := []string{}
	for _, entry := range raw {
		o, ok := parseObject(entry)
		if !ok {
			continue
		}
		path, ok := objectString(o, "path")
		if !ok {
			continue
		}
		if normalized := normalizePath(path); normalized != nil {
			paths = append(paths, *normalized)
		}
	}
	return paths
}

func readSpan(call models.ToolCall) string {
	arguments := toolArguments(call)
	offset, hasOffset := arguments["offset"]
	limit, hasLimit := arguments["limit"]
	if !hasOffset && !hasLimit {
		return ""
	}
	return spanPart(offset, hasOffset) + ":" + spanPart(limit, hasLimit)
}

func spanPart(value jsontext.Value, present bool) string {
	if !present {
		return "nil"
	}
	value = value.Clone()
	_ = value.Compact()
	return string(value)
}

func truncateMiddle(message models.Message, text string, head, tail int) string {
	headEnd := validCut(text, head)
	tailStart := max(len(text)-tail, 0)
	for tailStart < len(text) && !utf8Boundary(text, tailStart) {
		tailStart++
	}
	note := evidenceNote(evidenceReference(text), message, text)
	return sanitizeExcerpt(text[:headEnd]) + "\n\n[... tool result middle pruned ...]" + note +
		"\n\n" + sanitizeExcerpt(text[tailStart:])
}

func failureExcerpt(message models.Message, name, text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	name = markerLabel(name, pruneNameLimit)
	head := "[historical " + pruneDebugQuote(name) + " failure; status unchanged; no resolution inferred]\n"
	marker := "\n[... old failure body omitted ...]\n"
	tail := "\n[recovery: the session journal keeps the full failure]"
	evidence := evidenceNote(evidenceReference(text), message, text)
	bodyBytes := max(limit-len(head)-len(marker)-len(tail)-len(evidence), 0)
	headEnd := validCut(text, bodyBytes*2/3)
	tailStart := max(len(text)-bodyBytes/3, 0)
	for tailStart < len(text) && !utf8Boundary(text, tailStart) {
		tailStart++
	}
	return head + sanitizeExcerpt(text[:headEnd]) + marker + sanitizeExcerpt(text[tailStart:]) + evidence + tail
}

func resultMarker(message models.Message, name, text string, excerptBytes int) string {
	name = markerLabel(name, pruneNameLimit)
	recovery := "recovery unavailable: no stable journal reference"
	if message.ToolCallID != nil && strings.TrimSpace(*message.ToolCallID) != "" {
		recovery = "the session journal keeps the full result"
	}
	marker := "[pruned: old " + pruneDebugQuote(name) + " result, " + strconv.Itoa(len(text)) +
		" bytes; status unchanged; " + recovery + "]"
	if excerptBytes > 0 {
		headEnd := validCut(text, excerptBytes)
		marker += "\n" + sanitizeExcerpt(text[:headEnd])
	}
	marker += evidenceNote(evidenceReference(text), message, text)
	return marker
}

func validCut(text string, cut int) int {
	cut = min(max(cut, 0), len(text))
	for cut > 0 && !utf8Boundary(text, cut) {
		cut--
	}
	return cut
}

func utf8Boundary(text string, index int) bool {
	if index <= 0 || index >= len(text) {
		return true
	}
	return text[index]&0xC0 != 0x80
}

// pruneDebugQuote quotes a string as Rust Debug output does.
func pruneDebugQuote(text string) string {
	var out strings.Builder
	out.WriteByte('"')
	for _, r := range text {
		switch r {
		case '\t':
			out.WriteString(`\t`)
		case '\r':
			out.WriteString(`\r`)
		case '\n':
			out.WriteString(`\n`)
		case 0:
			out.WriteString(`\0`)
		case '\\', '"':
			out.WriteByte('\\')
			out.WriteRune(r)
		default:
			if unicode.IsPrint(r) && !unicode.In(r, unicode.Mn, unicode.Me) {
				out.WriteRune(r)
			} else {
				fmt.Fprintf(&out, `\u{%x}`, r)
			}
		}
	}
	out.WriteByte('"')
	return out.String()
}
