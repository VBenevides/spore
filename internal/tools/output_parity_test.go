package tools

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func checkRaw(t *testing.T, text string, want sandbox.Output) {
	t.Helper()
	path := capturePathFromOutput(text)
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(filepath.Dir(path))) })
	var raw sandbox.Output
	if err := json.Unmarshal(data, &raw); err != nil {
		t.Fatal(err)
	}
	if raw != want {
		t.Errorf("raw capture differs: got %d/%d bytes, want %d/%d", len(raw.Stdout), len(raw.Stderr), len(want.Stdout), len(want.Stderr))
	}
}

func renderedShell(t *testing.T, command string, value sandbox.Output, reduction *bool) string {
	t.Helper()
	args := map[string]any{"command": command}
	if reduction != nil {
		args["reduce_output"] = *reduction
	}
	encoded, err := json.Marshal(args)
	if err != nil {
		t.Fatal(err)
	}
	text, operations, err := bashCall(t, []sandbox.Output{value}, string(encoded))
	if (err == nil) != (value.ExitCode == 0) {
		t.Fatalf("%s: exit %d: %v", command, value.ExitCode, err)
	}
	if err != nil {
		text = err.Error()
	}
	if len(operations) != 1 || operations[0].Kind != sandbox.OpShell || operations[0].Command != command {
		t.Fatal(operations)
	}
	checkRaw(t, text, value)
	return text
}

func TestBuildOutputKeepsDiagnosticsAndCapture(t *testing.T) {
	var progress strings.Builder
	for i := range 100 {
		fmt.Fprintf(&progress, "   Compiling crate_%d v0.1.0\n", i)
	}
	progress.WriteString("warning: keep this diagnostic\n  --> src/lib.rs:1:1\n    Finished `dev` profile target(s) in 1.0s\n")
	for _, command := range []string{"cargo build --workspace --locked --offline", "cargo check -p spore-tools", "cargo clippy --workspace --all-targets -- -D warnings"} {
		enabled := true
		text := renderedShell(t, command, sandbox.Output{Stdout: progress.String(), Stderr: "warning: keep stderr"}, &enabled)
		for _, want := range []string{"warning: keep this diagnostic", "warning: keep stderr", "Finished", "exit_code: 0"} {
			if !strings.Contains(text, want) {
				t.Error(command, "missing", want)
			}
		}
		if strings.Contains(text, "crate_99") {
			t.Error(command, "kept progress")
		}
	}
	// The tool envelope must not lose either recovery reference at the agent budget.
	value := sandbox.Output{Stdout: strings.Repeat("x", 65536), Stderr: "Full output: /output/private-log", Truncated: true}
	text := renderedShell(t, "fixture", value, nil)
	if len(text) > 65536 || !strings.Contains(text, "/output/private-log") {
		t.Error(len(text), "lost recovery reference")
	}
}

func TestRunnerOutputRetainsSummariesAndRawEvidence(t *testing.T) {
	for _, c := range []struct {
		command, stdout, stderr, want string
		code                          int
	}{
		{"cd /app && npx mocha test/*.js --reporter dot", strings.Repeat("  ․․․․․․․․․․\n", 100) + "\n1000 passing (2s)\n2 pending\n", "", "1000 passing", 0},
		{"node_modules/.bin/mocha test/hash.js", "AssertionError: missing field\n" + strings.Repeat("suite detail\n", 1000) + "\n198 passing\n1 failing\n", "backend warning\n", "1 failing", 1},
		{"go test ./...", "ok  example/pkg  0.004s\n", "", "ok  example/pkg", 0},
		{"pytest -q", "FAILED test_x\nshort failure detail\n1 failed\n", "", "short failure detail", 1},
		{"pytest -q", ".\n.\n2 passed in 0.01s\n", "", "2 passed in 0.01s", 0},
		{"go test ./...", "FAIL example/pkg\n", "undefined: DefaultConfig\n" + strings.Repeat("build detail\n", 3000) + "\nFAIL compiler\n", "FAIL example/pkg", 1},
		{"npx mocha test/hash.js", strings.Repeat("waiting\n", 1000) + "\ndeadline exceeded\n", "", "deadline exceeded", 124},
	} {
		text := renderedShell(t, c.command, sandbox.Output{Stdout: c.stdout, Stderr: c.stderr, ExitCode: c.code}, nil)
		if !strings.Contains(text, c.want) || !strings.Contains(text, fmt.Sprintf("exit_code: %d", c.code)) || len(text) >= 48*1024 {
			t.Errorf("%s: %d bytes, missing %q", c.command, len(text), c.want)
		}
	}
}

func TestTestPreviewsRespectReductionAndTruncation(t *testing.T) {
	var lines strings.Builder
	for i := range 240 {
		if i == 120 {
			lines.WriteString("warning: middle diagnostic must stay visible\n")
		} else {
			fmt.Fprintf(&lines, "log %d: %s\n", i, strings.Repeat("fixture output ", 3))
		}
	}
	lines.WriteString("TEST SUMMARY: 100 passed\n")
	for _, c := range []struct {
		command                     string
		code                        int
		enabled, truncated, bounded bool
	}{
		{"npx mocha test/hash.js", 0, true, false, true},
		{"npx mocha test/hash.js", 1, true, false, true},
		{"go test ./...", 0, true, false, true},
		{"pytest -q", 1, true, false, true},
		{"npm test", 0, true, false, true},
		{"cargo test", 0, true, false, true},
		{"git diff", 0, true, false, false},
		{"fixture", 0, true, false, false},
		{"npx mocha test/hash.js", 0, false, false, false},
		{"npx mocha test/hash.js", 0, true, true, false},
	} {
		text := renderedShell(t, c.command, sandbox.Output{Stdout: lines.String(), Stderr: "stderr evidence\n", ExitCode: c.code, Truncated: c.truncated}, &c.enabled)
		for _, want := range []string{fmt.Sprintf("exit_code: %d", c.code), "stderr evidence", "middle diagnostic must stay visible", "TEST SUMMARY: 100 passed"} {
			if !strings.Contains(text, want) {
				t.Error(c.command, "missing", want)
			}
		}
		if c.bounded {
			if len(text) >= 9*1024 || !strings.Contains(text, "lines omitted") || !strings.Contains(text, "Reduced ") {
				t.Error(c.command, len(text), "unbounded preview")
			}
		} else if !strings.Contains(text, lines.String()) || strings.Contains(text, "Reduced ") {
			t.Error(c.command, "changed raw preview")
		}
	}
}

func TestMochaReductionOptOutAndFailures(t *testing.T) {
	var lines strings.Builder
	for i := range 100 {
		fmt.Fprintf(&lines, "  ✓ should preserve field %d\n", i)
	}
	lines.WriteString("  100 passing (2s)\nwarning: inspect backend coverage\n")
	for _, command := range []string{"mocha test/hash.js", "npx mocha test/hash.js --timeout 60000", "cd /app && npx --no-install mocha test/hash.js --timeout 60000"} {
		for _, c := range []struct {
			code    int
			enabled bool
		}{{0, true}, {1, true}, {0, false}} {
			text := renderedShell(t, command, sandbox.Output{Stdout: lines.String(), Stderr: "backend diagnostic\n", ExitCode: c.code}, &c.enabled)
			for _, want := range []string{"100 passing (2s)", "warning: inspect backend coverage", "backend diagnostic"} {
				if !strings.Contains(text, want) {
					t.Error(command, "missing", want)
				}
			}
			if c.code == 0 && c.enabled {
				if len(text) >= lines.Len()/2 || !strings.Contains(text, "Reduced ") {
					t.Error(command, "not reduced")
				}
			} else if !strings.Contains(text, lines.String()) || strings.Contains(text, "Reduced ") {
				t.Error(command, "changed failure or opt-out")
			}
		}
	}
	var rustTests strings.Builder
	for i := range 100 {
		fmt.Fprintf(&rustTests, "test suite::case_%d ... ok\n", i)
	}
	renderedShell(t, "cargo test --workspace", sandbox.Output{Stdout: rustTests.String()}, nil)
}

func TestShellReadBatchShapeAndFailedReads(t *testing.T) {
	const version = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	text, operations, err := bashCall(t, []sandbox.Output{
		{Stdout: "[{},{}]"}, {}, {Stdout: `[{"version":"` + version + `","start":1,"end":2},{"version":"` + version + `","start":3,"end":4}]`},
	}, `{"command":"cat one && cat two"}`)
	if err != nil || !strings.Contains(text, `recorded edit receipt for "one" Read-Range: 1-2`) || !strings.Contains(text, `recorded edit receipt for "two" Read-Range: 3-4`) {
		t.Fatal(text, err)
	}
	if len(operations) != 3 || operations[0].Kind != sandbox.OpReadBatch || operations[1].Kind != sandbox.OpShell || operations[2].Kind != sandbox.OpReadBatch {
		t.Fatal(operations)
	}
	for i, limit := range map[int]int{0: 1, 2: 2000} {
		if len(operations[i].Requests) != 2 {
			t.Fatal(operations[i])
		}
		for _, request := range operations[i].Requests {
			if request.Offset == nil || *request.Offset != 1 || request.Limit == nil || *request.Limit != limit {
				t.Error(request)
			}
		}
	}
	for _, truncated := range []bool{false, true} {
		_, operations, err := bashCall(t, []sandbox.Output{{Stdout: "[{}]"}, {Stdout: "partial output", Stderr: "read failed", ExitCode: 2, Truncated: truncated}}, `{"command":"cat file"}`)
		if err == nil {
			t.Fatal("failed read succeeded")
		}
		for _, want := range []string{"status: failed", "exit_code: 2", "partial output", "read failed"} {
			if !strings.Contains(err.Error(), want) {
				t.Error(err, "missing", want)
			}
		}
		if len(operations) != 2 || strings.Contains(err.Error(), "recorded edit receipt") {
			t.Error(err, len(operations))
		}
	}
}

func TestTruncatedShellReadsKeepExactRequests(t *testing.T) {
	for _, c := range []struct {
		command string
		reads   []string
	}{
		{"cat file", []string{`{"path":"file","offset":1,"limit":2000}`}},
		{"cd /app && sed -n '700,750p' lib/ansible/module_utils/basic.py && echo '---' && sed -n '2005,2050p' lib/ansible/module_utils/basic.py", []string{
			`{"path":"/app/lib/ansible/module_utils/basic.py","offset":700,"limit":51}`,
			`{"path":"/app/lib/ansible/module_utils/basic.py","offset":2005,"limit":46}`,
		}},
	} {
		for _, value := range []sandbox.Output{
			{Stdout: "VISIBLE-SHELL-OUTPUT", Stderr: "Full output: /private/raw-capture (private directory)", Truncated: true},
			{Stdout: strings.Repeat("x", 51201) + "VISIBLE-SHELL-OUTPUT", Stderr: "Full output: /private/raw-capture (private directory)"},
			{Stdout: "VISIBLE-SHELL-OUTPUT", Stderr: strings.Repeat("x", 51201) + "\nFull output: /private/raw-capture (private directory)"},
		} {
			encoded, err := json.Marshal(map[string]string{"command": c.command})
			if err != nil {
				t.Fatal(err)
			}
			probe := "[" + strings.TrimSuffix(strings.Repeat("{},", len(c.reads)), ",") + "]"
			text, operations, err := bashCall(t, []sandbox.Output{{Stdout: probe}, value}, string(encoded))
			if err != nil {
				t.Fatal(err)
			}
			for _, want := range []string{"status: ok", "exit_code: 0", "truncated: true", "VISIBLE-SHELL-OUTPUT", "Full output: /private/raw-capture", "no edit receipts were recorded", "preserve offset and limit"} {
				if !strings.Contains(text, want) {
					t.Error(c.command, "missing", want)
				}
			}
			var reads []map[string]any
			for _, line := range strings.Split(text, "\n") {
				if strings.HasPrefix(line, "  {") {
					var read map[string]any
					if err := json.Unmarshal([]byte(strings.TrimSpace(line)), &read); err != nil {
						t.Fatal(err)
					}
					reads = append(reads, read)
				}
			}
			if len(reads) != len(c.reads) {
				t.Fatal(reads)
			}
			for i, expected := range c.reads {
				var want map[string]any
				testutil.Check(t, json.Unmarshal([]byte(expected), &want))
				gotJSON, _ := json.Marshal(reads[i], json.Deterministic(true))
				wantJSON, _ := json.Marshal(want, json.Deterministic(true))
				if string(gotJSON) != string(wantJSON) {
					t.Error(string(gotJSON), string(wantJSON))
				}
			}
			if len(operations) != 2 || strings.Contains(text, "execution denied") || strings.Contains(text, "note: recorded edit receipt") {
				t.Error(len(operations), "a truncated read created a receipt")
			}
		}
	}
}

func TestShellTimeoutRange(t *testing.T) {
	for _, value := range []string{"0", "-1", "-9223372036854775808"} {
		_, operations, err := bashCall(t, nil, `{"command":"true","timeout_ms":`+value+`}`)
		if err == nil || !strings.Contains(err.Error(), "between 1 and 2147483647") || len(operations) != 0 {
			t.Error(value, err, operations)
		}
	}
}
