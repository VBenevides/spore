package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestInspectExposesFixedOperations(t *testing.T) {
	tool := Inspect()
	if !tool.ReadOnly() {
		t.Fatal("inspect is not read only")
	}
	if safe, ok := tool.(interface{ ParallelSafe() bool }); !ok || !safe.ParallelSafe() {
		t.Fatal("inspect is not parallel safe")
	}
	definition := tool.Definition()
	if definition.Name != "inspect" {
		t.Fatal(definition.Name)
	}
	for _, want := range []string{"No shell", "file writes", "arbitrary command execution", "list_dir", "/etc"} {
		if !strings.Contains(definition.Description, want) {
			t.Fatalf("missing %q in %s", want, definition.Description)
		}
	}
	if snippet, ok := tool.(interface{ PromptSnippet() string }); !ok || snippet.PromptSnippet() == "" {
		t.Fatal("missing prompt snippet")
	}
	var schema map[string]any
	if err := json.Unmarshal(definition.Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	required := schema["required"].([]any)
	if len(required) != 1 || required[0] != "operation" {
		t.Fatal(required)
	}
	values := schema["properties"].(map[string]any)["operation"].(map[string]any)["enum"].([]any)
	expected := []string{"uname", "whoami", "id", "os_release", "disk_usage", "memory", "uptime", "processes", "list_dir", "systemctl_status"}
	if len(values) != len(expected) {
		t.Fatal(values)
	}
	for index, value := range values {
		if value != expected[index] {
			t.Fatalf("enum %v", values)
		}
	}
	for _, builtin := range Builtins() {
		if builtin.Definition().Name == "inspect" {
			t.Fatal("inspect in builtins")
		}
	}
}

func TestInspectEveryOperationLowers(t *testing.T) {
	cases := []struct {
		name, args string
		expected   policy.Inspection
	}{
		{"uname", `{"operation":"uname"}`, policy.Inspection{Kind: "uname"}},
		{"whoami", `{"operation":"whoami"}`, policy.Inspection{Kind: "who_am_i"}},
		{"id", `{"operation":"id"}`, policy.Inspection{Kind: "id"}},
		{"os_release", `{"operation":"os_release"}`, policy.Inspection{Kind: "os_release"}},
		{"disk_usage", `{"operation":"disk_usage"}`, policy.Inspection{Kind: "disk_usage"}},
		{"memory", `{"operation":"memory"}`, policy.Inspection{Kind: "memory"}},
		{"uptime", `{"operation":"uptime"}`, policy.Inspection{Kind: "uptime"}},
		{"processes", `{"operation":"processes"}`, policy.Inspection{Kind: "processes"}},
		{"list_dir", `{"operation":"list_dir","path":"/etc"}`, policy.Inspection{Kind: "list_dir", Path: "/etc"}},
		{"systemctl_status", `{"operation":"systemctl_status","unit":"nginx.service"}`, policy.Inspection{Kind: "systemctl_status", Unit: "nginx.service"}},
	}
	var outputs []sandbox.Output
	for range cases {
		outputs = append(outputs, sandbox.Output{Stdout: "host output\n"})
	}
	environment := &sandbox.FakeEnvironment{Outputs: outputs}
	tool := Inspect()
	for _, test := range cases {
		output, err := tool.Execute(context.Background(), jsontext.Value(test.args), environment)
		if err != nil {
			t.Fatalf("%s: %v", test.name, err)
		}
		if !strings.HasPrefix(output, "operation: "+test.name+"\n") || !strings.Contains(output, "host output") {
			t.Fatalf("%s: %s", test.name, output)
		}
		operations := environment.Operations()
		last := operations[len(operations)-1]
		if last.Kind != sandbox.OpInspect || last.Inspection != test.expected || last.TimeoutMS != 10_000 {
			t.Fatalf("%s operation %+v", test.name, last)
		}
	}
	if len(environment.Operations()) != len(cases) {
		t.Fatal(len(environment.Operations()))
	}
}

func TestInspectInvalidArguments(t *testing.T) {
	tool := Inspect()
	environment := &sandbox.FakeEnvironment{}
	for _, test := range []struct{ args, field string }{
		{`{}`, "operation"},
		{`{"operation":"shell"}`, "operation"},
		{`{"operation":42}`, "operation"},
		{`{"operation":"uname","path":"/etc"}`, "path"},
		{`{"operation":"uname","unit":"nginx.service"}`, "unit"},
		{`{"operation":"list_dir"}`, "path"},
		{`{"operation":"list_dir","path":"/home/user"}`, "path"},
		{`{"operation":"list_dir","path":"/root"}`, "path"},
		{`{"operation":"list_dir","path":"../etc"}`, "path"},
		{`{"operation":"list_dir","path":"etc"}`, "path"},
		{`{"operation":"list_dir","path":"/etc/../home"}`, "path"},
		{`{"operation":"list_dir","path":"/etc","unit":"nginx.service"}`, "unit"},
		{`{"operation":"systemctl_status"}`, "unit"},
		{`{"operation":"systemctl_status","unit":"nginx.service;id"}`, "unit"},
		{`{"operation":"systemctl_status","unit":"/bin/sh"}`, "unit"},
		{`{"operation":"systemctl_status","unit":"nginx.service","path":"/etc"}`, "path"},
		{`{"operation":"uname","command":"id"}`, "command"},
	} {
		_, err := tool.Execute(context.Background(), jsontext.Value(test.args), environment)
		var denied *sandbox.Error
		if !errors.As(err, &denied) || denied.Kind != sandbox.KindDenied || !strings.Contains(err.Error(), test.field) {
			t.Errorf("%s: %v", test.args, err)
		}
	}
	if len(environment.Operations()) != 0 {
		t.Fatal("invalid inspect reached execution")
	}
	toolError := func(args string) string {
		_, err := tool.Execute(context.Background(), jsontext.Value(args), environment)
		if err == nil {
			t.Fatalf("%s accepted", args)
		}
		return err.Error()
	}
	path := toolError(`{"operation":"list_dir","path":"/home/user"}`)
	for _, want := range []string{`"path"`, "/etc", "/srv"} {
		if !strings.Contains(path, want) {
			t.Fatalf("missing %q in %s", want, path)
		}
	}
	if parent := toolError(`{"operation":"list_dir","path":"/etc/../home"}`); !strings.Contains(parent, "..") {
		t.Fatal(parent)
	}
	unit := toolError(`{"operation":"systemctl_status","unit":"nginx.service;id"}`)
	for _, want := range []string{`"unit"`, "ASCII"} {
		if !strings.Contains(unit, want) {
			t.Fatalf("missing %q in %s", want, unit)
		}
	}
}

func TestInspectFailedOutputBounded(t *testing.T) {
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{
		Stdout: strings.Repeat("x", 100_000), Stderr: "permission denied\n", ExitCode: 1,
	}}}
	_, err := Inspect().Execute(context.Background(), jsontext.Value(`{"operation":"processes"}`), environment)
	if err == nil {
		t.Fatal("expected failure")
	}
	var failed *sandbox.Error
	if !errors.As(err, &failed) || failed.Kind != sandbox.KindFailed {
		t.Fatalf("expected a failed operation, got %v", err)
	}
	message := failed.Message
	if !strings.HasPrefix(message, "operation: processes\n") {
		t.Error(message)
	}
	for _, want := range []string{"operation: processes\n", "stderr:\n", "permission denied", "truncated: true"} {
		if !strings.Contains(message, want) {
			t.Fatalf("missing %q in %s", want, message)
		}
	}
	if len(message) >= 70_000 {
		t.Fatalf("unbounded output %d", len(message))
	}
}

func TestReadWriteAndEditUseEnvironment(t *testing.T) {
	root := t.TempDir()
	environment := testEnvironment(t, root)
	tools := Builtins()
	if len(tools) != 6 {
		t.Fatal("unexpected builtin catalog", len(tools))
	}
	mustCall(t, tools, environment, "write", `{"path":"file","content":"one\r\ntwo\r\n"}`)
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"three"}`)
	if got := readFile(t, root, "file"); got != "one\r\nthree\r\n" {
		t.Fatalf("%q", got)
	}
	output := mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if !strings.Contains(output, "three") {
		t.Fatal(output)
	}
	if _, err := call(t, tools, environment, "read", `{"path":"file","operation":"shell"}`); err == nil {
		t.Fatal("unknown read field accepted")
	}
}

func TestEditsAutoReadAndRejectStale(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "α first\r\nβ second\r\nthird\r\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"first","new_text":"changed"}`)
	if !strings.Contains(readFile(t, root, "file"), "α changed\r\n") {
		t.Fatal("auto edit failed")
	}
	output := mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":1}`)
	if !strings.Contains(output, "Read-Range: 1-1") {
		t.Fatal(output)
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"third","new_text":"THIRD"}`); err == nil {
		t.Fatal("partial receipt authorized outside range")
	}
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	writeFile(t, root, "file", "external change\nα first\r\nβ second\r\nthird\r\n")
	if _, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"first","new_text":"changed"}`); err == nil {
		t.Fatal("stale version authorized")
	}
	if !strings.HasPrefix(readFile(t, root, "file"), "external change") {
		t.Fatal("failed edit changed file")
	}
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"β second\r\n","new_text":"β replaced\r\n"}`)
	if !strings.Contains(readFile(t, root, "file"), "β replaced\r\n") {
		t.Fatal("fresh read edit failed")
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"third","new_text":"THIRD"}`)
	if !strings.Contains(readFile(t, root, "file"), "THIRD\r\n") {
		t.Fatal("consuming edit failed")
	}
	tools[2].(interface{ ResetSession() }).ResetSession()
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"external change","new_text":"external changed"}`)
	if !strings.HasPrefix(readFile(t, root, "file"), "external changed") {
		t.Fatal("reset session edit failed")
	}
}

func TestAmbiguousEditDoesNotChangeFile(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "same same")
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if _, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"same","new_text":"bad"}`); err == nil {
		t.Fatal("ambiguous edit succeeded")
	}
	if got := readFile(t, root, "file"); got != "same same" {
		t.Fatal(got)
	}
}
