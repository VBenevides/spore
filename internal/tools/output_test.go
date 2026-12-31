package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func bashCall(t *testing.T, outputs []sandbox.Output, args string) (string, []sandbox.Operation, error) {
	t.Helper()
	environment := &sandbox.FakeEnvironment{Outputs: outputs}
	output, err := Builtins()[3].Execute(context.Background(), jsontext.Value(args), environment)
	return output, environment.Operations(), err
}

func TestBashOutputBasics(t *testing.T) {
	tool := Builtins()[3]
	definition := tool.Definition()
	if !strings.Contains(definition.Description, "300000 ms") || !strings.Contains(definition.Description, "raw capture") ||
		!strings.Contains(definition.Description, "jobs") || !strings.Contains(definition.Description, "Background") {
		t.Fatalf("description %q", definition.Description)
	}
	if snippet := tool.(interface{ PromptSnippet() string }).PromptSnippet(); !strings.Contains(snippet, "jobs") {
		t.Fatal(snippet)
	}
	var schema map[string]any
	if err := json.Unmarshal(definition.Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	timeoutMS := schema["properties"].(map[string]any)["timeout_ms"].(map[string]any)
	if timeoutMS["default"] != float64(300_000) || timeoutMS["maximum"] != float64(2147483647) {
		t.Fatalf("timeout schema %v", timeoutMS)
	}
	empty := &sandbox.FakeEnvironment{}
	for _, test := range []struct {
		args, must string
	}{
		{`{"command":"true","timeout_ms":2147483648}`, "between 1 and 2147483647"},
		{`{"command":""}`, "must not be empty"},
		{`{"command":"sleep 115; test -f .ouro/runs/x/.complete"}`, "Use blocking jobs start for long-running work. Sleep-polling is not allowed."},
		{`{"command":"true","timeout_ms":-1}`, "between 1 and 2147483647"},
	} {
		_, err := tool.Execute(context.Background(), jsontext.Value(test.args), empty)
		if err == nil || !strings.Contains(err.Error(), test.must) {
			t.Errorf("%s: %v", test.args, err)
		}
	}
}

func TestShellInspectionAndDefaultReduction(t *testing.T) {
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{}, {}}}
	tool := Builtins()[3]
	if _, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"pwd"}`), environment); err != nil {
		t.Fatal(err)
	}
	if _, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"pwd; true"}`), environment); err != nil {
		t.Fatal(err)
	}
	operations := environment.Operations()
	if len(operations) != 2 || operations[0].Kind != sandbox.OpInspect || operations[1].Kind != sandbox.OpShell {
		t.Fatalf("operations %+v", operations)
	}
}

func TestShellOutputReductionModes(t *testing.T) {
	var original strings.Builder
	for index := 0; index < 100; index++ {
		original.WriteString("test suite::case_" + intText(index) + " ... ok\n")
	}
	text := original.String()
	for _, test := range []struct {
		command string
		enabled bool
		reduced bool
	}{
		{"cargo test", false, false},
		{"cd /app && cargo test", false, false},
		{"cd /app && cargo test", true, true},
		{"cd /app && cargo test && cargo build", true, false},
		{"cd /app && cargo test | cat", true, false},
		{"cargo test | cat", true, false},
		{"cargo test; cargo build", true, false},
		{"cargo test && cargo build", true, false},
		{"cargo test\ncargo build", true, false},
		{"jest test/hash.js", true, false},
		{"node script.js", true, false},
		{"cargo test --workspace --locked --offline", true, true},
		{"cargo test -p spore-tools --test output filter -- --nocapture", true, true},
		{"cargo test", true, true},
	} {
		encoded, _ := json.Marshal(test.command, json.Deterministic(true))
		args := fmt.Sprintf(`{"command":%s,"reduce_output":%t}`, encoded, test.enabled)
		output, operations, err := bashCall(t, []sandbox.Output{{Stdout: text, ExitCode: 0}}, args)
		if err != nil {
			t.Fatalf("%s: %v", test.command, err)
		}
		if len(operations) != 1 || operations[0].Kind != sandbox.OpShell || operations[0].Command != test.command {
			t.Fatalf("%s operations %+v", test.command, operations)
		}
		if !strings.Contains(output, "Private raw capture:") {
			t.Fatalf("%s no capture: %s", test.command, output)
		}
		reference := capturePathFromOutput(output)
		data, err := os.ReadFile(reference)
		if err != nil {
			t.Fatalf("%s capture %v", test.command, err)
		}
		var raw map[string]any
		if err := json.Unmarshal(data, &raw); err != nil {
			t.Fatal(err)
		}
		if raw["stdout"] != text || raw["stderr"] != "" || raw["exit_code"] != float64(0) || raw["truncated"] != false {
			t.Fatalf("%s raw %v", test.command, raw)
		}
		if strings.Contains(output, "Reduced ") != test.reduced {
			t.Fatalf("%s reduced mismatch: %s", test.command, output)
		}
		if test.reduced {
			if strings.Contains(output, "case_99") {
				t.Fatalf("%s reduction kept case_99", test.command)
			}
		} else if !strings.Contains(output, text) {
			t.Fatalf("%s lost original output", test.command)
		}
		t.Cleanup(func() { testutil.Check(t, os.RemoveAll(filepath.Dir(reference))) })
	}
}

func TestShellStatusClassification(t *testing.T) {
	for _, test := range []struct {
		command string
		code    int
		stderr  string
		expect  string
		ok      bool
	}{
		{"cd /app && grep needle file", 1, "", "status: no_match", true},
		{"rg needle src", 1, "", "status: no_match", true},
		{`cd /app && grep -rn "a\|b" src | head -30 && git log | head -5`, 1, "", "status: failed", false},
		{"cd /app && grep -rn needle src | head -30", 1, "", "status: no_match", true},
		{"grep -rn needle src --include=*.js | tail -n 5 && grep x y", 1, "", "status: no_match", true},
		{"grep needle f | sort", 1, "", "status: failed", false},
		{"grep needle f | head > out", 1, "", "status: failed", false},
		{"cd /app && grep needle file | head", 141, "", "status: sigpipe", true},
		{"cd /app && pytest -q", 1, "", "status: failed", false},
		{"cd /app && true; false", 1, "", "status: failed", false},
		{"grep needle file && false", 1, "", "status: failed", false},
		{"grep needle file; false", 1, "", "status: failed", false},
		{"printf grep && false", 1, "", "status: failed", false},
		{"npx mocha test/hash.js --grep needle", 1, "", "status: failed", false},
		{"cd /app && grep needle file", 1, "cd: permission denied", "status: failed", false},
		{"grep needle file", 2, "grep: invalid option", "status: failed", false},
		{"rg needle src", 127, "rg: command not found", "status: failed", false},
		{`grep "needle" file`, 1, "", "status: no_match", true},
		{`grep -rn "a\|b" src | head -30`, 1, "", "status: no_match", true},
		{`rg -n 'needle|other' src --glob '*.js' | tail -n 5`, 1, "", "status: no_match", true},
		{`cd /app && grep "needle" file | head -n 20`, 1, "", "status: no_match", true},
		{`grep "needle" file | head`, 141, "", "status: sigpipe", true},
		{`grep "needle" missing`, 1, "grep: missing: No such file or directory", "status: failed", false},
		{`grep --invalid "needle" file`, 2, "grep: unrecognized option", "status: failed", false},
		{`cd /missing && grep "needle" file`, 1, "bash: cd: /missing: No such file or directory", "status: failed", false},
		{`grep "needle" file | head > out`, 1, "", "status: failed", false},
		{`grep "needle" file | cat`, 1, "", "status: failed", false},
		{`grep "needle" file && false`, 1, "", "status: failed", false},
		{`grep "unterminated file`, 1, "", "status: failed", false},
		{`grep $(echo needle) file`, 1, "", "status: failed", false},
		{`npx mocha --grep "needle"`, 1, "", "status: failed", false},
		{`printf "grep needle"`, 1, "", "status: failed", false},
		{`grep "needle" file`, 127, "grep: command not found", "status: failed", false},
		{`grep "needle" file`, 1, "grep: warning: something", "status: failed", false},
	} {
		encodedCommand, _ := json.Marshal(test.command, json.Deterministic(true))
		encodedStderr, _ := json.Marshal(test.stderr, json.Deterministic(true))
		args := fmt.Sprintf(`{"command":%s}`, encodedCommand)
		output, _, err := bashCall(t, []sandbox.Output{{Stdout: "", Stderr: test.stderr, ExitCode: test.code}}, args)
		text := output
		if err != nil {
			text = err.Error()
		}
		if !strings.Contains(text, test.expect) {
			t.Errorf("%s (exit %d): expected %q in %q", test.command, test.code, test.expect, text)
		}
		if (err == nil) != test.ok {
			t.Errorf("%s: ok=%v err=%v", test.command, test.ok, err)
		}
		_ = encodedStderr
	}
}

func TestShellNoMatchAndSigpipeNotes(t *testing.T) {
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{
		{Stdout: "", Stderr: "", ExitCode: 1},
		{Stdout: "", Stderr: "", ExitCode: 141},
		{Stdout: "", Stderr: "", ExitCode: 1},
	}}
	tool := Builtins()[3]
	output, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"grep missing file"}`), environment)
	if err != nil || !strings.Contains(output, "exit status 1 is a normal search result") {
		t.Fatalf("no match %v %q", err, output)
	}
	output, err = tool.Execute(context.Background(), jsontext.Value(`{"command":"grep x file | head"}`), environment)
	if err != nil || !strings.Contains(output, "pipeline reader exited early") {
		t.Fatalf("sigpipe %v %q", err, output)
	}
	_, err = tool.Execute(context.Background(), jsontext.Value(`{"command":"true; false"}`), environment)
	if err == nil || !strings.Contains(err.Error(), "compound shell") {
		t.Fatalf("compound %v", err)
	}
}

func TestShellFailureEvidenceAndLongOutput(t *testing.T) {
	output, _, err := bashCall(t, []sandbox.Output{{Stdout: "test result: FAILED. 79 passed; 1 failed\n", ExitCode: 101}}, `{"command":"cargo test | grep FAILED | head -6"}`)
	if err == nil || !strings.Contains(err.Error(), "failure: exit 101 · test result: FAILED") ||
		!strings.Contains(err.Error(), "rightmost failing stage") || strings.Contains(err.Error(), "final or short-circuited") {
		t.Fatalf("pipeline %v %q", err, output)
	}
	_, _, err = bashCall(t, []sandbox.Output{{Stderr: "bash: cd: /nope: No such file or directory\n", ExitCode: 1}}, `{"command":"cd /nope; ls"}`)
	if err == nil || !strings.Contains(err.Error(), "failure: exit 1 · bash: cd: /nope: No such file or directory") || !strings.Contains(err.Error(), "compound shell") {
		t.Fatalf("cd failure %v", err)
	}
	output, _, err = bashCall(t, []sandbox.Output{{Stdout: strings.Repeat("x", 60000) + "THE_END"}}, `{"command":"fixture"}`)
	if err != nil || !strings.Contains(output, "THE_END") || !strings.Contains(output, "truncated: true") || !strings.HasSuffix(output, "THE_END") || len(output) > 50*1024+1024 {
		t.Fatalf("long output %v len %d", err, len(output))
	}
}

func TestShellFileReadReceipts(t *testing.T) {
	const version = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	tool := Builtins()[3]
	for _, test := range []struct{ command, start, end, rangeText string }{
		{"sed -n '1,5p' file", "1", "5", "1-5"},
		{"cat file", "1", "3", "1-3"},
	} {
		probe := `[{}]`
		receipt := fmt.Sprintf(`[{"version":"%s","start":%s,"end":%s}]`, version, test.start, test.end)
		environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: probe}, {}, {Stdout: receipt}}}
		output, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"`+test.command+`"}`), environment)
		if err != nil {
			t.Fatalf("%s: %v", test.command, err)
		}
		if !strings.Contains(output, `recorded edit receipt for "file" Read-Range: `+test.rangeText) ||
			strings.Contains(output, "shell file reads do not create edit receipts") {
			t.Fatalf("%s output %q", test.command, output)
		}
		if len(environment.Operations()) != 3 {
			t.Fatalf("%s operations %d", test.command, len(environment.Operations()))
		}
	}
}

func TestShellTruncatedReadNotice(t *testing.T) {
	tool := Builtins()[3]
	command := "cd /app && sed -n '700,750p' lib/ansible/module_utils/basic.py && echo '---' && sed -n '2005,2050p' lib/ansible/module_utils/basic.py"
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{
		{Stdout: `[{},{}]`},
		{Stdout: "VISIBLE-SHELL-OUTPUT", Stderr: "Full output: /private/raw-capture (private directory)", Truncated: true},
	}}
	encoded, _ := json.Marshal(command, json.Deterministic(true))
	output, err := tool.Execute(context.Background(), jsontext.Value(`{"command":`+string(encoded)+`}`), environment)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"status: ok", "exit_code: 0", "truncated: true", "VISIBLE-SHELL-OUTPUT", "Full output: /private/raw-capture", "no edit receipts were recorded", "preserve offset and limit"} {
		if !strings.Contains(output, want) {
			t.Fatalf("missing %q in %s", want, output)
		}
	}
	var arguments []map[string]any
	for _, line := range strings.Split(output, "\n") {
		if strings.HasPrefix(line, "  {") {
			var value map[string]any
			if err := json.Unmarshal([]byte(strings.TrimSpace(line)), &value); err != nil {
				t.Fatal(err)
			}
			arguments = append(arguments, value)
		}
	}
	if len(arguments) != 2 ||
		arguments[0]["path"] != "/app/lib/ansible/module_utils/basic.py" || arguments[0]["offset"] != float64(700) || arguments[0]["limit"] != float64(51) ||
		arguments[1]["offset"] != float64(2005) || arguments[1]["limit"] != float64(46) {
		t.Fatalf("arguments %v", arguments)
	}
	if len(environment.Operations()) != 2 {
		t.Fatalf("operations %d", len(environment.Operations()))
	}
}

func TestShellOtherHintsAndStreamRendering(t *testing.T) {
	for _, test := range []struct {
		command string
		hint    bool
	}{
		{"head -n 20 file", true},
		{"pytest | tail -20", false},
		{"grep needle file", false},
	} {
		environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{}}}
		output, err := Builtins()[3].Execute(context.Background(), jsontext.Value(`{"command":"`+test.command+`"}`), environment)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(output, "shell file reads do not create edit receipts") != test.hint {
			t.Errorf("%s hint mismatch: %s", test.command, output)
		}
	}
	render := func(output sandbox.Output) string {
		environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{output}}
		text, err := Builtins()[3].Execute(context.Background(), jsontext.Value(`{"command":"fixture"}`), environment)
		if err != nil {
			t.Fatal(err)
		}
		return text
	}
	text := render(sandbox.Output{})
	if !strings.Contains(text, "exit_code: 0") || strings.Contains(text, "truncated:") || strings.Contains(text, "stderr:") || strings.Contains(text, "stdout:") {
		t.Fatal(text)
	}
	if text := render(sandbox.Output{Truncated: true}); !strings.Contains(text, "truncated: true") {
		t.Fatal(text)
	}
	if text := render(sandbox.Output{Stderr: "warning: keep stderr"}); !strings.Contains(text, "stderr:\nwarning: keep stderr") || strings.Contains(text, "stdout:") {
		t.Fatal(text)
	}
	if text := render(sandbox.Output{Stdout: "visible stdout"}); !strings.Contains(text, "stdout:\nvisible stdout") || strings.Contains(text, "stderr:") {
		t.Fatal(text)
	}
	if text := render(sandbox.Output{Stdout: "stdout body", Stderr: "stderr body"}); !strings.Contains(text, "stderr:\nstderr body\nstdout:\nstdout body") {
		t.Fatal(text)
	}
}

func TestShellTestNote(t *testing.T) {
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "1 passed"}}}
	output, err := Builtins()[3].Execute(context.Background(), jsontext.Value(`{"command":"cargo test -q"}`), environment)
	if err != nil || !strings.Contains(output, "note: command exited 0.") || !strings.Contains(output, "Inspect runner summaries before claiming test success") {
		t.Fatalf("%v %s", err, output)
	}
	environment = &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "1 failed", ExitCode: 1}}}
	_, err = Builtins()[3].Execute(context.Background(), jsontext.Value(`{"command":"cargo test -q"}`), environment)
	if err == nil || strings.Contains(err.Error(), "note: command exited 0.") {
		t.Fatalf("%v", err)
	}
}
