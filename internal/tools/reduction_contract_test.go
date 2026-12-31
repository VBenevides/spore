package tools

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
)

func reduceOwned(t *testing.T, command, original string) sandbox.Output {
	t.Helper()
	profile, ok := classify(command)
	if !ok {
		t.Fatal("unclassified command", command)
	}
	output := sandbox.Output{Stdout: original, Stderr: "warning: keep stderr"}
	host := t.TempDir()
	if _, err := reduceForTest(profile, &output, host, host); err != nil {
		t.Fatal(err)
	}
	checkRaw(t, output.Stdout, sandbox.Output{Stdout: original, Stderr: "warning: keep stderr"})
	if output.Stderr != "warning: keep stderr" || output.ExitCode != 0 {
		t.Fatal("reduction changed status or stderr")
	}
	return output
}

func TestReductionBoundsVisibleOutputAndPreservesRecovery(t *testing.T) {
	var original strings.Builder
	for index := range 4000 {
		fmt.Fprintf(&original, "line %05d %s\n", index, strings.Repeat("x", 200))
	}
	if original.Len() >= maxReductionInputBytes {
		t.Fatal("fixture exceeds the input gate")
	}
	for _, c := range []struct {
		command string
		budget  int
	}{{"rg needle .", maxVisibleBytes}, {"cargo test", maxTestVisibleBytes}} {
		output := reduceOwned(t, c.command, original.String())
		if len(output.Stdout) > c.budget ||
			(!strings.Contains(output.Stdout, "lines omitted") && !strings.Contains(output.Stdout, "bytes omitted")) {
			t.Error(c.command, "output exceeded its budget or omitted the recovery notice", len(output.Stdout))
		}
	}
}

func TestReductionKeepsUnknownLinesAndPrivateEvidence(t *testing.T) {
	var original strings.Builder
	for index := range 100 {
		fmt.Fprintf(&original, "test suite::case_%d ... ok\n", index)
	}
	original.WriteString("unknown detail\ntest odd name ... ok\ntest src/lib.rs - example (line 4) ... ok\ntest result: ok. 100 passed\n")
	output := reduceOwned(t, "cargo test", original.String())
	if len(output.Stdout) >= original.Len() || strings.Contains(output.Stdout, "case_99") {
		t.Error("test reduction did not remove known progress")
	}
	for _, want := range []string{"unknown detail", "test odd name ... ok", "test result: ok"} {
		if !strings.Contains(output.Stdout, want) {
			t.Error("missing diagnostic", want)
		}
	}
	info, err := os.Stat(capturePathFromOutput(output.Stdout))
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal("raw evidence is not private", err)
	}
}

func TestReductionCombinesBuildProgressAndDocPasses(t *testing.T) {
	var original strings.Builder
	for index := range 20 {
		fmt.Fprintf(&original, "   Compiling dependency_%d v0.1.0\n", index)
	}
	original.WriteString("    Finished `test` profile target(s) in 1.0s\n     Running unittests src/lib.rs\nrunning 3 tests\ntest alpha::one ... ok\ntest alpha::two ... ok\ntest src/lib.rs - example (line 4) ... ok\n\ntest result: ok. 3 passed; 0 failed\n")
	output := reduceOwned(t, "cargo test", original.String())
	for _, want := range []string{"3 successful test lines and 20 cargo progress lines", "Running unittests src/lib.rs", "test result: ok"} {
		if !strings.Contains(output.Stdout, want) {
			t.Error("missing", want)
		}
	}
	for _, hidden := range []string{"alpha::one", "src/lib.rs - example", "dependency_19"} {
		if strings.Contains(output.Stdout, hidden) {
			t.Error("kept progress", hidden)
		}
	}
}

func TestRecoveryCaptureSeparatesHostAndVisiblePaths(t *testing.T) {
	host := t.TempDir()
	var original strings.Builder
	for index := range 100 {
		fmt.Fprintf(&original, "test suite::case_%d ... ok\n", index)
	}
	output := sandbox.Output{Stdout: original.String(), Stderr: "warning: keep stderr"}
	profile, _ := classify("cargo test")
	if _, err := reduceForTest(profile, &output, host, "/output"); err != nil {
		t.Fatal(err)
	}
	reference := capturePathFromOutput(output.Stdout)
	if !strings.HasPrefix(reference, "/output/") || strings.Contains(output.Stdout, host) ||
		!strings.HasPrefix(filepath.Base(filepath.Dir(reference)), "spore-reduced-") {
		t.Fatal("capture exposes a host path or invalid directory", reference)
	}
	path := filepath.Join(host, strings.TrimPrefix(reference, "/output/"))
	text := "Private raw capture: " + path + ". Retained"
	checkRaw(t, text, sandbox.Output{Stdout: original.String(), Stderr: "warning: keep stderr"})
	for _, c := range []struct {
		path string
		mode os.FileMode
	}{{path, 0o600}, {filepath.Dir(path), 0o700}} {
		info, err := os.Stat(c.path)
		if err != nil || info.Mode().Perm() != c.mode {
			t.Error("capture permissions differ", c.path, err)
		}
	}
}
