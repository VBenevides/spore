package agent

import (
	"encoding/json/jsontext"
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func fixtureTracker() *verificationTracker {
	return newVerificationTracker([stateDimensions]string{"s", "i", "d", "c", "e"})
}

func bashCall(id, command string) models.ToolCall {
	return models.ToolCall{ID: id, Name: "bash", Arguments: mustEncode(map[string]string{"command": command})}
}

func passed(t *verificationTracker, call models.ToolCall, request int) protocol.VerificationEvidenceEvent {
	message := models.ToolMessage(call.ID, "status: ok", false)
	return t.observeTest(call, &message, "", request)[0].(protocol.VerificationEvidenceEvent)
}

func TestPriorResult(t *testing.T) {
	tracker := fixtureTracker()
	check := bashCall("1", "cargo test -p spore-agent")
	if first := passed(tracker, check, 1); first.Applicability != "current" || first.PriorApplicable {
		t.Error(first)
	}
	second := passed(tracker, bashCall("2", "cargo test -p spore-agent"), 2)
	if !second.PriorApplicable || *second.PriorStatus != "passed" || second.Status != "passed" {
		t.Error(second)
	}
	if _, ok := tracker.successfulCheck(); ok {
		t.Error("nothing changed yet")
	}
}

func TestEachDimensionInvalidates(t *testing.T) {
	for dimension := range stateDimensions {
		tracker := fixtureTracker()
		check := bashCall("check", "cargo test")
		passed(tracker, check, 1)
		events := tracker.sync(dimension, "changed")
		event := events[0].(protocol.VerificationEvidenceEvent)
		found := tracker.lookup(commandDigest(check))
		if len(events) != 1 || *event.InvalidatedBy != dimension.String() || event.Applicability != "stale" ||
			found.kind != staleResult || !strings.Contains(found.reason, dimension.String()) {
			t.Error(dimension, event, found)
		}
		if tracker.sync(dimension, "changed") != nil {
			t.Error("equal signature", dimension)
		}
	}
	for path, want := range map[string]stateDimension{
		"src/lib.rs": sourceState, "tests/fixtures/input.txt": inputState,
		"Cargo.toml": dependencyState, "config/service.yaml": configurationState,
	} {
		edit := models.ToolCall{ID: "e", Name: "edit", Arguments: mustEncode(map[string]string{"path": path})}
		if got := mutationDimensions(edit); !slices.Equal(got, []stateDimension{want}) {
			t.Error(path, got)
		}
	}
}

func TestClassification(t *testing.T) {
	for _, test := range []struct {
		command, text string
		isError       bool
		status        string
		complete      bool
		labels        string
	}{
		{"cargo test", "tool test not executed: execution denied: x", true, "denied", false, "command"},
		{"cargo test", "Tests incomplete: 3 of 10", false, "incomplete", false, "command incomplete:tests-incomplete"},
		{"cargo test --backend bubblewrap", "status: ok", false, "passed", false, "backend:bubblewrap"},
		{"cargo test --all-backends", "status: ok", false, "passed", true, "backend:all"},
		{"cargo test --backends bubblewrap,docker", "status: ok", false, "passed", false, "backend:bubblewrap backend:docker"},
	} {
		status, covered := classifyTestMessage(bashCall("x", test.command), test.text, test.isError)
		if status != test.status || covered.complete != test.complete || strings.Join(covered.labels, " ") != test.labels {
			t.Error(test.command, status, covered)
		}
	}
	for command, want := range map[string]bool{
		"cargo test": true, "cd a && go test ./...": true, "pytest -q": true,
		"mypytest": false, "cargo testing": false, "xcargo test cargo test": true, "echo": false,
	} {
		if isTestCheck(bashCall("x", command)) != want {
			t.Error(command)
		}
	}
	a := models.ToolCall{Name: "bash", Arguments: jsontext.Value(`{"a":1,"b":12345678901234567890}`)}
	b := models.ToolCall{Name: "bash", Arguments: jsontext.Value(`{ "b":12345678901234567890, "a":1 }`)}
	c := models.ToolCall{Name: "bash", Arguments: jsontext.Value(`{"a":1,"b":12345678901234567891}`)}
	if commandDigest(a) != commandDigest(b) || commandDigest(a) == commandDigest(c) || string(b.Arguments)[0:2] != "{ " {
		t.Error("digest")
	}
}

func TestMissingState(t *testing.T) {
	tracker := newVerificationTracker([stateDimensions]string{"", "i", "d", "c", "e"})
	check := bashCall("check", "cargo test")
	event := passed(tracker, check, 1)
	if event.StateSHA256 != nil || event.Applicability != "unknown" || event.PriorApplicable ||
		tracker.lookup(commandDigest(check)).reason != "missing state fingerprint" {
		t.Error(event)
	}
	tracker.sync(sourceState, "s")
	if tracker.unknown != "" {
		t.Error("state is complete now")
	}
}

func TestRecordsAreBounded(t *testing.T) {
	tracker := fixtureTracker()
	var oldest string
	var event protocol.VerificationEvidenceEvent
	for index := range maxVerificationRecords + 8 {
		command := "cargo test"
		for backend := range 12 {
			command += fmt.Sprintf(" --backend b-%d-%d", index, backend)
		}
		call := bashCall(fmt.Sprint(index, strings.Repeat("x", 300)), command)
		if index == 0 {
			oldest = commandDigest(call)
		}
		event = passed(tracker, call, index)
	}
	if len(tracker.records) != maxVerificationRecords || tracker.dropped != 8 ||
		tracker.lookup(oldest).reason != "verification record limit" {
		t.Error(len(tracker.records), tracker.dropped)
	}
	if len(event.ID) != maxToolIDChars || len(event.Coverage) != maxCoverageLabels || event.CoverageComplete ||
		len(event.CommandSHA256) != 64 || len(*event.StateSHA256) != 64 {
		t.Error(event)
	}
}

func TestGroupAndCheck(t *testing.T) {
	tracker := fixtureTracker()
	test := bashCall("check", "cargo test")
	edit := models.ToolCall{ID: "batch", Name: "edit", Arguments: jsontext.Value(`{"files":[{"path":"a"}]}`)}
	passed(tracker, test, 1)
	failure := models.ToolMessage("batch", "boom", true)
	if got := mutationOutcome(edit, &failure, ""); got != "partial" {
		t.Error(got)
	}
	events := tracker.observeGroup([]models.ToolCall{edit, test}, []models.Message{failure, models.ToolMessage("check", "ok", false)}, 3, "")
	if len(events) != 2 {
		t.Fatal(events)
	}
	if request, ok := tracker.successfulCheck(); !ok || request != 3 {
		t.Error(request, ok)
	}
	tracker.observeUnexecuted([]models.ToolCall{edit}, statusCancelled)
	if _, ok := tracker.successfulCheck(); ok {
		t.Error("stale check")
	}
}
