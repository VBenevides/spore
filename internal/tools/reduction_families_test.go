package tools

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
)

func TestReductionEveryFamilyKeepsDiagnostics(t *testing.T) {
	lines := func(count int, line func(int) string) string {
		var out strings.Builder
		for index := range count {
			out.WriteString(line(index))
		}
		return out.String()
	}
	format := func(layout string) func(int) string {
		return func(index int) string { return strings.ReplaceAll(layout, "{n}", fmt.Sprint(index)) }
	}
	bounded := lines(1000, format("content line {n}\n"))
	const passes, omitted = "100 successful test lines", "middle lines omitted"
	for _, c := range []struct{ command, original, absent, retained, description string }{
		{"npm test", "> demo@1.0.0 test\n> jest\n" + lines(100, format("✓ case_{n} (1 ms)\n")) + "Tests: 100 passed\n", "case_99", "Tests: 100 passed", passes},
		{"pnpm install", lines(100, format("Progress: resolved {n}, reused 0, downloaded 0, added 0\n")) + "Done in 1.2s using pnpm v9.0.0\n", "Progress: resolved 99", "Done in 1.2s", "100 package install notice lines"},
		{"yarn install", lines(100, format("[2/4] Fetching packages... {n}\n")) + "Done in 1.2s.\n", "[2/4] Fetching packages... 99", "Done in 1.2s.", "100 package install notice lines"},
		{"bun test", lines(100, format("✓ bun case_{n} 1ms\n")) + " 100 pass\n", "bun case_99", "100 pass", passes},
		{"pytest -q", lines(100, format("tests/test_case.py::test_{n} PASSED [ {n}%]\n")) + "=== 100 passed in 0.12s ===\n", "test_99 PASSED", "100 passed", passes},
		{"go test ./...", lines(100, format("=== RUN   TestCase{n}\n--- PASS: TestCase{n} (0.00s)\n")) + "ok  example/pkg 0.12s\n", "TestCase99", "ok  example/pkg", passes},
		{"make", lines(100, format("make[1]: Entering directory '/tmp/{n}'\n[ {n}%] Building C object x.c.o\n")) + "make: Nothing to be done for 'all'.\n", "Entering directory '/tmp/99'", "Nothing to be done", "200 make progress lines"},
		{"git status", lines(100, format("(use \"git add <file>...\" to update what will be committed)\n")) + "On branch main\nnothing to commit, working tree clean\n", "use \"git add", "On branch main", "100 git status hint lines"},
		{"git diff", bounded, "content line 500\n", "content line 999", omitted},
		{"git log --oneline", bounded, "content line 500\n", "content line 999", omitted},
		{"rg needle .", bounded, "content line 500\n", "content line 999", omitted},
		{"grep -r needle .", bounded, "content line 500\n", "content line 999", omitted},
		{"ls -la", bounded, "content line 500\n", "content line 999", omitted},
		{"find .", bounded, "content line 500\n", "content line 999", omitted},
		{"docker ps", bounded, "content line 500\n", "content line 999", omitted},
		{"podman images", bounded, "content line 500\n", "content line 999", omitted},
	} {
		profile, ok := classify(c.command)
		if !ok {
			t.Fatal("not classified:", c.command)
		}
		host := t.TempDir()
		output := sandbox.Output{Stdout: c.original, Stderr: "warning: keep stderr"}
		if _, err := reduceForTest(profile, &output, host, host); err != nil {
			t.Fatal(c.command, err)
		}
		if !strings.Contains(output.Stdout, c.description) || !strings.Contains(output.Stdout, c.retained) ||
			strings.Contains(output.Stdout, c.absent) || output.Stderr != "warning: keep stderr" || output.ExitCode != 0 {
			t.Error(c.command, output.Stdout)
		}
		data, err := os.ReadFile(capturePathFromOutput(output.Stdout))
		if err != nil {
			t.Fatal(c.command, err)
		}
		var raw map[string]any
		if json.Unmarshal(data, &raw) != nil || raw["stdout"] != c.original || raw["stderr"] != "warning: keep stderr" {
			t.Error(c.command, "raw capture mismatch")
		}
	}
}
