// The verification tracker remembers which test commands passed and on which
// state. A change of a file, of the input, of the policy or of the host makes
// an old result stale. Its hashes live only in one interaction.

package agent

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	maxVerificationRecords = 32
	maxCoverageLabels      = 8
	maxLabelChars          = 64
	maxToolIDChars         = 128
)

type stateDimension int

const (
	sourceState stateDimension = iota
	inputState
	dependencyState
	configurationState
	environmentState
	stateDimensions
)

var dimensionNames = [stateDimensions]string{"source", "input", "dependency", "configuration", "environment"}

func (d stateDimension) String() string { return dimensionNames[d] }

// Verification statuses. The empty status means that no status is known.
const (
	statusPassed      = "passed"
	statusFailed      = "failed"
	statusIncomplete  = "incomplete"
	statusCancelled   = "cancelled"
	statusDenied      = "denied"
	statusInterrupted = "interrupted"
	statusUnknown     = "unknown"
)

type coverage struct {
	labels   []string
	complete bool
}

// snapshot holds one hash for each dimension. An empty hash is unknown.
type snapshot [stateDimensions]string

type verificationRecord struct {
	toolID, toolName, command string
	state                     string
	snapshot                  snapshot
	status                    string
	coverage                  coverage
	modelRequests             int
	changed                   []stateDimension // set when the result is stale
	staleReason               string
}

func (r *verificationRecord) event(applicability string, priorApplicable bool, priorStatus, reason string) Event {
	names := make([]string, len(r.changed))
	for i, dimension := range r.changed {
		names[i] = dimension.String()
	}
	return protocol.VerificationEvidenceEvent{
		ID: r.toolID, Tool: r.toolName, CommandSHA256: r.command,
		StateSHA256: optional(r.state), Status: r.status,
		Coverage: r.coverage.labels, CoverageComplete: r.coverage.complete,
		Applicability: applicability, PriorApplicable: priorApplicable,
		PriorStatus: optional(priorStatus), InvalidatedBy: optional(strings.Join(names, ",")),
		Reason: optional(reason),
	}
}

func optional(value string) *string {
	if value == "" {
		return nil
	}
	return &value
}

type lookupKind int

const (
	noResult lookupKind = iota
	currentResult
	staleResult
	unknownResult
)

type lookup struct {
	kind   lookupKind
	status string
	reason string
}

type verificationTracker struct {
	signatures, snapshot snapshot
	unknown              string
	records              []verificationRecord
	dropped              uint64
	mutated              bool
}

func digest(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

// newVerificationTracker takes one signature for each dimension. An empty
// signature means that the state is unknown.
func newVerificationTracker(signatures [stateDimensions]string) *verificationTracker {
	t := &verificationTracker{}
	for dimension, signature := range signatures {
		if signature == "" {
			t.unknown = "missing state fingerprint"
			continue
		}
		t.signatures[dimension] = digest([]byte(signature))
		t.snapshot[dimension] = digest([]byte(stateDimension(dimension).String() + ":" + t.signatures[dimension]))
	}
	return t
}

func (t *verificationTracker) currentState() string {
	if t.unknown != "" {
		return ""
	}
	data := []byte("spore-verification-state-v1\x00")
	for dimension, value := range t.snapshot {
		if value == "" {
			return ""
		}
		data = append(data, stateDimension(dimension).String()+"\x00"+value+"\x00"...)
	}
	return digest(data)
}

func (t *verificationTracker) sync(dimension stateDimension, signature string) []Event {
	hashed := digest([]byte(signature))
	old := t.signatures[dimension]
	if old == hashed {
		return nil
	}
	t.signatures[dimension] = hashed
	if old == "" && t.snapshot[dimension] == "" {
		t.snapshot[dimension] = digest([]byte(dimension.String() + ":" + hashed))
		if !slices.Contains(t.snapshot[:], "") {
			t.unknown = ""
		}
		return t.invalidate()
	}
	return t.change([]stateDimension{dimension}, hashed, "host-state-changed")
}

func (t *verificationTracker) observeMutation(call models.ToolCall, outcome string) []Event {
	t.mutated = true
	token := digest([]byte(commandDigest(call) + ":" + digest([]byte(call.ID))))
	return t.change(mutationDimensions(call), token, outcome)
}

func (t *verificationTracker) change(dimensions []stateDimension, token, outcome string) []Event {
	var seen [stateDimensions]bool
	for _, dimension := range dimensions {
		if seen[dimension] || t.snapshot[dimension] == "" {
			continue
		}
		seen[dimension] = true
		t.snapshot[dimension] = digest([]byte(dimension.String() + ":" + t.snapshot[dimension] + ":" + token + ":" + outcome))
	}
	return t.invalidate()
}

func (t *verificationTracker) invalidate() []Event {
	var events []Event
	for i := range t.records {
		record := &t.records[i]
		if record.state == "" || record.staleReason != "" {
			continue
		}
		var changed []stateDimension
		var names []string
		for dimension := range stateDimensions {
			if record.snapshot[dimension] != t.snapshot[dimension] {
				changed = append(changed, dimension)
				names = append(names, dimension.String())
			}
		}
		if len(changed) == 0 {
			continue
		}
		record.changed = changed
		record.staleReason = strings.Join(names, ", ") + " changed after verification"
		events = append(events, record.event("stale", false, "", record.staleReason))
	}
	return events
}

func validDigest(value string) bool {
	return len(value) == 64 && !strings.ContainsFunc(value, func(r rune) bool {
		return (r < '0' || r > '9') && (r < 'a' || r > 'f')
	})
}

// lookup finds the last result of a command.
func (t *verificationTracker) lookup(command string) lookup {
	if t.unknown != "" {
		return lookup{kind: unknownResult, reason: t.unknown}
	}
	current := t.currentState()
	for i := len(t.records) - 1; i >= 0; i-- {
		record := &t.records[i]
		switch {
		case record.command != command:
			continue
		case record.state == "":
			return lookup{kind: unknownResult, reason: "missing state fingerprint"}
		case !validDigest(record.state) || slices.Contains(record.snapshot[:], ""):
			return lookup{kind: unknownResult, reason: "invalid state fingerprint"}
		case record.staleReason != "":
			return lookup{kind: staleResult, reason: record.staleReason}
		case record.state == current && record.snapshot == t.snapshot:
			return lookup{kind: currentResult, status: record.status}
		}
		return lookup{kind: staleResult, reason: "state differs from tested state"}
	}
	if t.dropped > 0 {
		return lookup{kind: unknownResult, reason: "verification record limit"}
	}
	return lookup{}
}

// observeTest records one test command. message is nil when the call has no
// result, and missing then gives the status.
func (t *verificationTracker) observeTest(call models.ToolCall, message *models.Message, missing string, modelRequests int) []Event {
	var status string
	var covered coverage
	if message != nil {
		status, covered = classifyTestMessage(call, message.Text, message.IsError)
	} else {
		status = missing
		if status == "" {
			status = statusUnknown
		}
		covered = commandCoverage(stringArgument(call, "command"))
		covered.complete = false
		covered.labels = append(covered.labels, "status:"+status)
	}
	if len(covered.labels) > maxCoverageLabels {
		covered.labels, covered.complete = covered.labels[:maxCoverageLabels], false
	}
	for i := range covered.labels {
		covered.labels[i] = firstChars(covered.labels[i], maxLabelChars)
	}
	command := commandDigest(call)
	prior := t.lookup(command)
	state := t.currentState()
	applicability := statusUnknown
	if state != "" {
		applicability = "current"
	}
	record := verificationRecord{
		toolID: firstChars(call.ID, maxToolIDChars), toolName: firstChars(call.Name, maxLabelChars),
		command: command, state: state, snapshot: t.snapshot, status: status,
		coverage: covered, modelRequests: modelRequests,
	}
	event := record.event(applicability, prior.kind == currentResult, prior.status, prior.reason)
	t.records = append(t.records, record)
	if extra := len(t.records) - maxVerificationRecords; extra > 0 {
		t.records = slices.Delete(t.records, 0, extra)
		t.dropped += uint64(extra)
	}
	return []Event{event}
}

// successfulCheck gives the model request of a complete pass on the current
// state, after a change.
func (t *verificationTracker) successfulCheck() (int, bool) {
	state := t.currentState()
	if !t.mutated || state == "" {
		return 0, false
	}
	for i := len(t.records) - 1; i >= 0; i-- {
		record := &t.records[i]
		if record.status == statusPassed && record.coverage.complete && record.staleReason == "" &&
			record.state == state && record.snapshot == t.snapshot {
			return record.modelRequests, true
		}
	}
	return 0, false
}

func firstChars(value string, limit int) string {
	if utf8.RuneCountInString(value) <= limit {
		return value
	}
	return string([]rune(value)[:limit])
}

func stringArgument(call models.ToolCall, name string) string {
	value, _ := stringOf(members(call.Arguments)[name])
	return value
}

// commandDigest is equal for equal calls, in any member order.
func commandDigest(call models.ToolCall) string {
	arguments := call.Arguments.Clone()
	if arguments.Compact(jsontext.ReorderRawObjects(true)) != nil {
		arguments = call.Arguments
	}
	return digest(append([]byte(call.Name+"\x00"), arguments...))
}

func mutationDimensions(call models.ToolCall) []stateDimension {
	var paths []string
	arguments := members(call.Arguments)
	if path, ok := stringOf(arguments["path"]); ok {
		paths = append(paths, path)
	}
	var files []jsontext.Value
	if arguments["files"].Kind() == '[' && json.Unmarshal(arguments["files"], &files) == nil {
		for _, file := range files {
			if path, ok := stringOf(members(file)["path"]); ok {
				paths = append(paths, path)
			}
		}
	}
	if len(paths) == 0 {
		return []stateDimension{sourceState}
	}
	var dimensions []stateDimension
	for _, path := range paths {
		if dimension := classifyMutationPath(path); !slices.Contains(dimensions, dimension) {
			dimensions = append(dimensions, dimension)
		}
	}
	return dimensions
}

var dependencyFiles = []string{
	"cargo.toml", "cargo.lock", "package.json", "package-lock.json", "yarn.lock",
	"pnpm-lock.yaml", "requirements.txt", "pyproject.toml", "poetry.lock",
	"go.mod", "go.sum", "gemfile", "gemfile.lock", "pom.xml", "build.gradle",
	"build.gradle.kts", "composer.json", "composer.lock",
}

func lowerASCII(text string) string {
	data := []byte(text)
	for i, b := range data {
		if b >= 'A' && b <= 'Z' {
			data[i] = b + 'a' - 'A'
		}
	}
	return string(data)
}

func classifyMutationPath(path string) stateDimension {
	normalized := lowerASCII(strings.ReplaceAll(path, `\`, "/"))
	file := normalized[strings.LastIndexByte(normalized, '/')+1:]
	if slices.Contains(dependencyFiles, file) || strings.HasPrefix(file, "requirements-") {
		return dependencyState
	}
	if strings.Contains(normalized, "/fixtures/") || strings.Contains(normalized, "/inputs/") ||
		strings.Contains(normalized, "/testdata/") || strings.Contains(file, "fixture") ||
		strings.HasPrefix(file, "input.") || file == "input" {
		return inputState
	}
	extension := ""
	if i := strings.LastIndexByte(file, '.'); i >= 0 {
		extension = file[i+1:]
	}
	if strings.HasPrefix(file, ".") || strings.Contains(file, "config") || strings.Contains(file, "settings") ||
		slices.Contains([]string{"cfg", "conf", "ini", "env", "yaml", "yml"}, extension) {
		return configurationState
	}
	return sourceState
}

func backendLabel(raw string) string {
	var cleaned []rune
	for _, r := range raw {
		if (r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-' || r == '_') && len(cleaned) < 32 {
			cleaned = append(cleaned, r)
		}
	}
	name := lowerASCII(string(cleaned))
	if slices.Contains([]string{"none", "bubblewrap", "docker", "podman", "all"}, name) {
		return "backend:" + name
	}
	return "backend-sha256:" + digest([]byte(raw))[:16]
}

// commandCoverage reads which backends a test command covers.
func commandCoverage(command string) coverage {
	tokens := strings.Fields(command)
	var labels []string
	subset, all := false, false
	add := func(value string) {
		for item := range strings.SplitSeq(value, ",") {
			all = all || item == "all"
			labels = append(labels, backendLabel(item))
		}
	}
	for index := 0; index < len(tokens); index++ {
		token := tokens[index]
		switch token {
		case "--all-backends":
			all = true
			labels = append(labels, "backend:all")
		case "--backend", "--backends":
			subset = true
			if index+1 < len(tokens) {
				index++
				add(tokens[index])
			} else {
				labels = append(labels, "backend:missing")
			}
		default:
			for _, prefix := range []string{"--backend=", "SPORE_BACKEND=", "SPORE_BACKENDS=", "SPORE_AGENT_BACKEND="} {
				if value, ok := strings.CutPrefix(token, prefix); ok {
					subset = true
					add(value)
					break
				}
			}
		}
	}
	slices.Sort(labels)
	labels = slices.Compact(labels)
	if len(labels) == 0 {
		return coverage{[]string{"command"}, true}
	}
	return coverage{labels, all && !subset}
}

var incompletePhrases = [][2]string{
	{"tests incomplete", "incomplete:tests-incomplete"},
	{"tests skipped", "incomplete:tests-skipped"},
	{"incomplete result", "incomplete:result"},
	{"partial results", "incomplete:partial-results"},
	{"not all tests", "incomplete:not-all-tests"},
	{"skipped backends", "incomplete:skipped-backends"},
	{"verification incomplete", "incomplete:verification"},
}

func incompleteMarker(text string) string {
	lower := lowerASCII(text)
	if strings.Contains(text, "result truncated") || strings.Contains(text, "[tool result truncated]") ||
		strings.Contains(lower, "output truncated") || strings.Contains(lower, "truncated: true") {
		return "incomplete:tool-output-truncated"
	}
	for _, phrase := range incompletePhrases {
		if strings.Contains(lower, phrase[0]) {
			return phrase[1]
		}
	}
	return ""
}

func classifyTestMessage(call models.ToolCall, text string, isError bool) (string, coverage) {
	covered := commandCoverage(stringArgument(call, "command"))
	if isError {
		covered.complete = false
		lower := lowerASCII(text)
		switch {
		case strings.Contains(lower, "cancel"):
			return statusCancelled, covered
		case strings.Contains(lower, "not executed") && (strings.Contains(lower, "denied") || strings.Contains(lower, "approval") || strings.Contains(lower, "skipped")):
			return statusDenied, covered
		case strings.Contains(lower, "interrupt"):
			return statusInterrupted, covered
		}
		return statusFailed, covered
	}
	if marker := incompleteMarker(text); marker != "" {
		covered.labels = append(covered.labels, marker)
		covered.complete = false
		return statusIncomplete, covered
	}
	return statusPassed, covered
}

var checkMarkers = []string{
	"pytest", "cargo test", "go test", "npm test", "pnpm test", "yarn test",
	"bun test", "make test", "ansible-test",
}

func wordByte(b byte) bool {
	return b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9' || b == '_'
}

func commandContains(command, phrase string) bool {
	for from := 0; ; {
		index := strings.Index(command[from:], phrase)
		if index < 0 {
			return false
		}
		start := from + index
		end := start + len(phrase)
		if (start == 0 || !wordByte(command[start-1])) && (end == len(command) || !wordByte(command[end])) {
			return true
		}
		from = end
	}
}

// isTestCheck finds a known test command that bash runs.
func isTestCheck(call models.ToolCall) bool {
	command := stringArgument(call, "command")
	return call.Name == "bash" && slices.ContainsFunc(checkMarkers, func(marker string) bool {
		return commandContains(command, marker)
	})
}

func isMutation(call models.ToolCall) bool { return call.Name == "edit" || call.Name == "write" }

func mutationOutcome(call models.ToolCall, message *models.Message, missing string) string {
	if message == nil {
		if missing == "" {
			return statusUnknown
		}
		return missing
	}
	if !message.IsError {
		return "success"
	}
	lower := lowerASCII(message.Text)
	switch {
	case strings.Contains(lower, "cancel"):
		return statusCancelled
	case strings.Contains(lower, "not executed") || strings.Contains(lower, "denied"):
		return statusDenied
	case strings.Contains(lower, "interrupt"):
		return statusInterrupted
	case call.Name == "edit" && members(call.Arguments)["files"] != nil:
		return "partial"
	}
	return statusFailed
}

// observeGroup records the changes and the tests of a group of calls.
func (t *verificationTracker) observeGroup(calls []models.ToolCall, messages []models.Message, modelRequests int, missing string) []Event {
	var events []Event
	for _, call := range calls {
		var message *models.Message
		for i := range messages {
			if id := messages[i].ToolCallID; id != nil && *id == call.ID {
				message = &messages[i]
				break
			}
		}
		if isMutation(call) {
			events = append(events, t.observeMutation(call, mutationOutcome(call, message, missing))...)
		}
		if isTestCheck(call) {
			events = append(events, t.observeTest(call, message, missing, modelRequests)...)
		}
	}
	return events
}

func (t *verificationTracker) observeUnexecuted(calls []models.ToolCall, status string) []Event {
	var events []Event
	for _, call := range calls {
		if isMutation(call) {
			events = append(events, t.observeMutation(call, status)...)
		}
	}
	return events
}

func interruptedStatus(ctx context.Context, err error) string {
	switch {
	case errors.Is(err, policy.ErrDenied) || errors.Is(err, sandbox.ErrDenied):
		return statusDenied
	case errors.Is(err, sandbox.ErrCancelled) || ctx.Err() != nil || strings.Contains(err.Error(), "cancelled"):
		return statusCancelled
	}
	return statusInterrupted
}

func inputSignature(history []models.Message) string {
	var data []byte
	for _, message := range history {
		if message.Role == "user" {
			data = binary.LittleEndian.AppendUint64(data, uint64(len(message.Text)))
			data = append(data, message.Text...)
			data = binary.LittleEndian.AppendUint64(data, uint64(len(message.Images)))
		}
	}
	return digest(data)
}

func environmentSignature(environment sandbox.Environment, model models.ModelInfo) string {
	data, err := json.Marshal([]any{environment.Isolation(), model}, json.Deterministic(true))
	if err != nil {
		return ""
	}
	return digest(data)
}
