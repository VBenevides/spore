package agent

import (
	"context"
	"encoding/json/jsontext"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func evidence(t *testing.T, events []Event) protocol.VerificationEvidenceEvent {
	t.Helper()
	for _, event := range events {
		if found, ok := event.(protocol.VerificationEvidenceEvent); ok {
			return found
		}
	}
	t.Fatal("no evidence", events)
	return protocol.VerificationEvidenceEvent{}
}

func editCall(path string) models.ToolCall {
	return models.ToolCall{ID: "edit", Name: "edit", Arguments: mustEncode(map[string]string{"path": path, "old_text": "old", "new_text": "new"})}
}

func TestUnfinishedMutationsMakeEvidenceStale(t *testing.T) {
	for _, outcome := range []string{"failed", "denied", "partial", "cancelled", "interrupted"} {
		tracker := fixtureTracker()
		check := bashCall("check", "pytest -q")
		passed(tracker, check, 1)
		events := tracker.observeMutation(editCall("src/lib.rs"), outcome)
		found := tracker.lookup(commandDigest(check))
		if !tracker.mutated || found.kind != staleResult || !strings.Contains(found.reason, "source changed") || evidence(t, events).Applicability != "stale" {
			t.Error(outcome, found)
		}
	}
}

func TestMutationAndHostChangesInvalidateTheirDimension(t *testing.T) {
	check := bashCall("check", "cargo test")
	stale := func(tracker *verificationTracker, events []Event, dimension stateDimension) {
		t.Helper()
		found := tracker.lookup(commandDigest(check))
		if found.kind != staleResult || !strings.Contains(found.reason, dimension.String()) || *evidence(t, events).InvalidatedBy != dimension.String() {
			t.Error(dimension, found)
		}
	}
	for path, dimension := range map[string]stateDimension{
		"src/lib.rs": sourceState, "tests/fixtures/input.txt": inputState,
		"Cargo.toml": dependencyState, "config/service.yaml": configurationState,
	} {
		tracker := fixtureTracker()
		passed(tracker, check, 1)
		stale(tracker, tracker.observeMutation(editCall(path), "changed"), dimension)
	}
	for _, dimension := range []stateDimension{configurationState, environmentState} {
		tracker := fixtureTracker()
		passed(tracker, check, 1)
		stale(tracker, tracker.sync(dimension, "changed-signature"), dimension)
	}
}

func TestFailedAndCancelledChecksAreIncomplete(t *testing.T) {
	for _, test := range []struct{ command, text, status string }{
		{"pytest -q", "pytest failed", "failed"},
		{"cargo test", "operation cancelled", "cancelled"},
	} {
		status, covered := classifyTestMessage(bashCall("x", test.command), test.text, true)
		if status != test.status || covered.complete {
			t.Error(test.command, status, covered)
		}
	}
	tracker := fixtureTracker()
	passed(tracker, bashCall("subset", "cargo test --backend bubblewrap"), 1)
	if _, ok := tracker.successfulCheck(); ok {
		t.Error("a subset is not a successful check")
	}
}

func TestLegacyRecordsNeverClaimApplicability(t *testing.T) {
	check := bashCall("check", "cargo test")
	tracker := fixtureTracker()
	for _, test := range []struct{ state, reason string }{{"", "missing state fingerprint"}, {"old-fingerprint", "invalid state fingerprint"}} {
		tracker.records = append(tracker.records, verificationRecord{
			toolID: "old-check", toolName: "bash", command: commandDigest(check), state: test.state, status: "passed",
		})
		if found := tracker.lookup(commandDigest(check)); found.kind != unknownResult || found.reason != test.reason {
			t.Error(test, found)
		}
	}
}

type promptTool struct {
	name, snippet, parameters string
	write, hidden             bool
}

func (p promptTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: p.name, Description: "First sentence. Full schema details stay in the declaration.", Parameters: jsontext.Value(p.parameters)}
}
func (p promptTool) ReadOnly() bool        { return !p.write }
func (p promptTool) Exposed() bool         { return !p.hidden }
func (p promptTool) PromptSnippet() string { return p.snippet }
func (p promptTool) Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error) {
	panic("prompt fixtures do not execute")
}

func TestPromptSnippetsAndFallbackDescriptions(t *testing.T) {
	for snippet, want := range map[string]string{
		"Use one file.\nRead it first.": "Use one file. Read it first.", "": "First sentence", " \n\t": "First sentence",
	} {
		if got := ToolDescription(promptTool{snippet: snippet, parameters: `{}`}); got != want {
			t.Error(snippet, got)
		}
	}
}

func TestToolPromptUsesSelectorsAndHidesUnavailableTools(t *testing.T) {
	schema := func(field, values string) string {
		return `{"type":"object","properties":{"` + field + `":{"enum":[` + values + `]}}}`
	}
	tools := toolSet{
		"fixture":  promptTool{name: "fixture", write: true, parameters: schema("action", `"start","list"`)},
		"inspect":  promptTool{name: "inspect", parameters: schema("operation", `"help","disk_usage"`)},
		"hidden":   promptTool{name: "hidden", hidden: true, parameters: schema("action", `"secret"`)},
		"disabled": promptTool{name: "disabled", parameters: schema("action", `"secret"`)},
	}
	for _, mode := range []policy.Mode{policy.ModeExec, policy.ModePlan} {
		system := toolPrompt(tools, policy.NewToolPolicy(mode, "fixture", "inspect", "hidden"))
		for _, want := range []string{`operation=["help","disk_usage"]`, "Select actions with JSON arguments", "A list action lists that tool's records"} {
			if !strings.Contains(system, want) {
				t.Error(mode, want, system)
			}
		}
		if strings.Contains(system, `action=["start","list"]`) != (mode == policy.ModeExec) || strings.Contains(system, "secret") || strings.Contains(system, "discover_resources") {
			t.Error(mode, system)
		}
	}
}

func TestDiscoveryGuidanceNeedsAnAdvertisedDiscoveryTool(t *testing.T) {
	for _, test := range []struct {
		mode                               policy.Mode
		enabled, hidden, write, advertised bool
	}{
		{policy.ModeExec, true, false, false, true},
		{policy.ModePlan, true, false, false, true},
		{policy.ModeExec, false, false, false, false},
		{policy.ModeExec, true, true, false, false},
		{policy.ModePlan, true, false, true, false},
	} {
		tools := toolSet{"discover_resources": promptTool{name: "discover_resources", hidden: test.hidden, write: test.write, parameters: `{}`}}
		var names []string
		if test.enabled {
			names = []string{"discover_resources"}
		}
		system := toolPrompt(tools, policy.NewToolPolicy(test.mode, names...))
		for _, want := range []string{`{"type":"Tool","query":""}`, `{"type":"Tool","load":"name"}`, "type=Resource", "up to 20 results", "Discovery omits eager tools"} {
			if strings.Contains(system, want) != test.advertised {
				t.Error(test, want, system)
			}
		}
		if !test.advertised && system != "" {
			t.Error(test, system)
		}
	}
}

func TestFailedMultifileEditInvalidates(t *testing.T) {
	tracker := fixtureTracker()
	check := bashCall("check", "cargo test")
	passed(tracker, check, 1)
	batch := models.ToolCall{ID: "batch", Name: "edit", Arguments: jsontext.Value(`{"files":[{"path":"a","old_text":"old","new_text":"new"}]}`)}
	events := tracker.observeGroup([]models.ToolCall{batch}, []models.Message{models.ToolMessage("batch", "batch stopped after one file", true)}, 2, "")
	found := tracker.lookup(commandDigest(check))
	if !tracker.mutated || found.kind != staleResult || !strings.Contains(found.reason, "source changed") || *evidence(t, events).InvalidatedBy != "source" {
		t.Error(found, events)
	}
}

// transition runs a checkpoint transition over a journal with one message per
// line after the session header.
func transition(history, next []models.Message) (*ContextCheckpoint, error) {
	records := []jsontext.Value{jsontext.Value(`{"type":"session"}`)}
	for _, message := range history {
		records = append(records, mustEncode(map[string]any{"type": "message", "message": message}))
	}
	return CheckpointTransition(records, history, next)
}

func refused(t *testing.T, got *ContextCheckpoint, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != "agent stopped: "+want {
		t.Error(got, err)
	}
}

func TestCheckpointTransitionBoundaries(t *testing.T) {
	user, answer := models.UserMessage, func(s string) models.Message { return models.AssistantText(s) }
	history := []models.Message{user("old task"), answer("old answer"), user("current task")}
	next := []models.Message{answer("summary"), user("current task")}
	got, err := transition(history, next)
	if err != nil || got.Through != 2 || got.ActiveFrom != 4 || got.Summary != "summary" || got.PreservedUsers != nil {
		t.Fatal(got, err)
	}
	if got, err := transition(history[2:], history[2:]); got != nil || err != nil {
		t.Error("equal histories", got, err)
	}
	got, err = transition(history, []models.Message{answer("summary"), user("different task")})
	refused(t, got, err, "context transition must preserve user instructions and an exact complete suffix")
	for _, summary := range []models.Message{answer(""), user("summary")} {
		got, err = transition(history[2:], []models.Message{summary, user("current task")})
		refused(t, got, err, "context transition must retain complete active interactions")
	}
	got, err = transition(history[2:], next)
	refused(t, got, err, "context transition has no completed interaction to archive")
}

func TestCheckpointTransitionAroundContinuations(t *testing.T) {
	const resume = "Continue the interrupted work"
	line := func(message models.Message) jsontext.Value {
		return mustEncode(map[string]any{"type": "message", "message": message})
	}
	old, more := models.AssistantText("old answer"), models.AssistantText("more work")
	history := []models.Message{old, models.UserMessage(resume), more}
	records := []jsontext.Value{jsontext.Value(`{"type":"session"}`), line(old), ContinuationRecord(resume), line(more)}
	got, err := CheckpointTransition(records, history, []models.Message{models.AssistantText("summary"), history[1], more})
	if err != nil || got.Through != 0 || got.ActiveFrom != 3 || got.PreservedUsers == nil || len(got.PreservedUsers) != 0 {
		t.Fatal(got, err)
	}
	history = []models.Message{models.UserMessage("old task"), old, models.UserMessage("current task"), models.UserMessage(resume)}
	records = []jsontext.Value{jsontext.Value(`{"type":"session"}`), line(history[0]), line(old), line(history[2]), ContinuationRecord(resume)}
	got, err = CheckpointTransition(records, history, []models.Message{models.AssistantText("summary"), history[2], history[3]})
	refused(t, got, err, "context transition must retain a complete message suffix")
}

func TestLateCheckpointKeepsLargeUserMessagesAndProviderFields(t *testing.T) {
	var history, users []models.Message
	for i := range 48 {
		if i%2 != 0 {
			history = append(history, models.AssistantText("answer "+strconv.Itoa(i)))
			continue
		}
		message := models.UserMessage(strconv.Itoa(i) + " " + strings.Repeat("x", 8192))
		message.ProviderData = jsontext.Value(`{"synthetic_user_metadata":` + strconv.Itoa(i) + `}`)
		history = append(history, message)
	}
	cut := len(history) - 2
	for _, message := range history[:cut] {
		if message.Role == "user" {
			users = append(users, message)
		}
	}
	next := slices.Concat([]models.Message{models.AssistantText("summary")}, users, history[cut:])
	got, err := transition(history, next)
	if err != nil || got.Through != uint64(cut) || got.ActiveFrom != uint64(cut)+2 || !sameMessages(got.PreservedUsers, users) {
		t.Fatal(err)
	}
	next[1].ProviderData = jsontext.Value(`{"altered":true}`)
	if _, err := transition(history, next); err == nil {
		t.Error("accepted altered provider fields")
	}
}

// Pruning many tool calls stays near linear.
func TestCheckpointPruningScales(t *testing.T) {
	median := func(calls int) time.Duration {
		proposal := models.AssistantText("")
		var results []models.Message
		for i := range calls {
			id := "call-" + strconv.Itoa(i)
			proposal.ToolCalls = append(proposal.ToolCalls, call(id, "read"))
			results = append(results, models.ToolMessage(id, "ok", false))
		}
		history := slices.Concat([]models.Message{proposal}, results, []models.Message{models.UserMessage("current task")})
		samples := make([]time.Duration, 7)
		for i := range samples {
			started := time.Now()
			got, err := transition(history, []models.Message{models.AssistantText("summary"), models.UserMessage("current task")})
			samples[i] = time.Since(started)
			if err != nil || got.PreservedUsers == nil || len(got.PreservedUsers) != 0 {
				t.Fatal(got, err)
			}
		}
		slices.Sort(samples)
		return samples[len(samples)/2]
	}
	small, large := median(50), median(500)
	if large >= small*30+5*time.Millisecond {
		t.Error("500 calls took", large, "50 calls took", small)
	}
}

func TestSlimProjectionAppendsNewMessages(t *testing.T) {
	user, answer := models.UserMessage, func(s string) models.Message { return models.AssistantText(s) }
	projection := []models.Message{user("summary"), user("old"), answer("old answer")}
	history := []models.Message{user("old"), answer("old answer"), user("new"), answer("new answer")}
	entry := func(messages any) []jsontext.Value {
		return []jsontext.Value{mustEncode(map[string]any{"type": "compaction", "messages": messages})}
	}
	view, stale, err := restoreSlimView(entry(projection), history, 2)
	if err != nil || stale || !sameMessages(view, slices.Concat(projection, history[2:])) {
		t.Fatal(view, stale, err)
	}
	orphan := models.AssistantText("")
	orphan.ToolCalls = []models.ToolCall{call("missing", "read")}
	for _, invalid := range []any{"bad", []models.Message{orphan}} {
		view, stale, err := restoreSlimView(entry(invalid), history, 2)
		if err != nil || !stale || !sameMessages(view, history) {
			t.Error(view, stale, err)
		}
	}
	_, _, err = restoreSlimView(entry(projection), []models.Message{models.ToolMessage("orphan", "result", false)}, 1)
	if err == nil || err.Error() != "invalid Spore context history" {
		t.Error(err)
	}
}

// DeepSeek models write tool calls as text with either bar glyph.
func TestLeakedToolMarkupIsNotASideAnswer(t *testing.T) {
	for reply, refusedReply := range map[string]bool{
		"\n\n<|DSML| calls>\n<|DSML| invoke name=\"bash\">": true,
		"<\uff5cDSML\uff5c calls>":                          true,
		"The settings live in config.yml.":                  false,
	} {
		h := newHarness(t, replies(text(reply)))
		events := make(chan Event, 16)
		_, err := h.agent.SideComplete(t.Context(), "system", nil, "why", h.store, events, "btw")
		if (err != nil) != refusedReply {
			t.Error(reply, err)
		}
	}
}
