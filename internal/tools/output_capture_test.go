package tools

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func directCaptureEnvironment(t *testing.T, workspace, captures string, hostPaths bool) sandbox.Environment {
	t.Helper()
	backend := &sandbox.DirectBackend{Worker: os.Args[0]}
	environment, err := backend.Create(context.Background(), sandbox.Profile{
		Workspace: workspace, Scratch: captures, ReadOnlyRoots: []string{captures}, HostPaths: hostPaths,
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, environment.Shutdown()) })
	return environment
}

func captureReferenceFromOutput(t *testing.T, text string) string {
	t.Helper()
	_, after, found := strings.Cut(text, "Private raw capture: ")
	if !found {
		t.Fatalf("missing capture in %s", text)
	}
	reference, _, _ := strings.Cut(after, ". Retained")
	if reference == "" {
		t.Fatalf("missing capture reference in %s", text)
	}
	return reference
}

func TestReducedOutputReadableSameEnvironment(t *testing.T) {
	workspace := t.TempDir()
	captures := t.TempDir()
	var original strings.Builder
	for i := 0; i < 420; i++ {
		if i == 209 {
			original.WriteString("line-hidden-middle\n")
		} else {
			original.WriteString("line\n")
		}
	}
	writeFile(t, workspace, "fixture.txt", original.String())
	environment := directCaptureEnvironment(t, workspace, captures, false)
	tools := Builtins()
	read := tools[0]
	text := mustCall(t, tools, environment, "bash", `{"command":"rg line fixture.txt"}`)
	if !strings.Contains(text, "Private raw capture: ") || strings.Contains(text, "line-hidden-middle") {
		t.Fatal(text)
	}
	reference := captureReferenceFromOutput(t, text)
	if !strings.HasPrefix(reference, captures) {
		t.Fatal(reference)
	}
	recovered := mustCall(t, tools, environment, "read", `{"path":`+jsonString(reference)+`}`)
	if !strings.Contains(recovered, "line-hidden-middle") {
		t.Fatal("reduced capture unreadable")
	}
	data, err := os.ReadFile(reference)
	if err != nil {
		t.Fatal(err)
	}
	var raw map[string]any
	if err := json.Unmarshal(data, &raw); err != nil {
		t.Fatal(err)
	}
	if raw["stdout"] != original.String() || raw["stderr"] != "" || raw["exit_code"] != float64(0) || raw["truncated"] != false {
		t.Fatal(raw)
	}
	if info, err := os.Stat(reference); err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("capture mode %v %v", info, err)
	}
	if info, err := os.Stat(filepath.Dir(reference)); err != nil || info.Mode().Perm() != 0o700 {
		t.Fatalf("capture dir mode %v %v", info, err)
	}
	_, err = call(t, tools, environment, "write", `{"path":`+jsonString(reference)+`,"content":"overwrite"}`)
	if err == nil || !strings.Contains(err.Error(), "private output captures") {
		t.Fatalf("write capture error %v", err)
	}
	other := directCaptureEnvironment(t, workspace, t.TempDir(), true)
	_, err = read.Execute(context.Background(), []byte(`{"path":`+jsonString(reference)+`}`), other)
	if err == nil || !strings.Contains(err.Error(), "private output captures belong to another environment") {
		t.Fatalf("other env read error %v", err)
	}
	_, err = call(t, tools, other, "write", `{"path":`+jsonString(reference)+`,"content":"overwrite"}`)
	if err == nil || !strings.Contains(err.Error(), "private output captures") {
		t.Fatalf("other env write error %v", err)
	}
	checkRaw(t, text, sandbox.Output{Stdout: original.String()})
}

func TestCaptureBytesCases(t *testing.T) {
	huge := "huge-start-" + strings.Repeat("x", 1_200_000) + "\nhuge-end\n"
	cases := []struct {
		command string
		output  sandbox.Output
		failed  bool
	}{
		{"true", sandbox.Output{}, false},
		{"pytest -q", sandbox.Output{Stdout: "\x1b[31mFAILED one\x1b[0m\nprogress 1\rprogress 2\r2 failed\n"}, false},
		{"fixture", sandbox.Output{Stdout: huge}, false},
		{"fixture", sandbox.Output{Stdout: "tail-marker\n", Stderr: "Full output: /output/private-log (private directory; retained until removed)", ExitCode: 7, Truncated: true}, true},
	}
	for _, test := range cases {
		environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{test.output}}
		encoded, _ := json.Marshal(test.command, json.Deterministic(true))
		text, err := Builtins()[3].Execute(context.Background(), []byte(`{"command":`+string(encoded)+`}`), environment)
		if test.failed {
			if err == nil {
				t.Fatalf("%s expected failure", test.command)
			}
			text = err.Error()
		} else if err != nil {
			t.Fatalf("%s: %v", test.command, err)
		}
		if !strings.Contains(text, "Private raw capture: ") {
			t.Fatal(text)
		}
		reference := captureReferenceFromOutput(t, text)
		data, err := os.ReadFile(reference)
		if err != nil {
			t.Fatal(err)
		}
		var raw map[string]any
		if err := json.Unmarshal(data, &raw); err != nil {
			t.Fatal(err)
		}
		if raw["stdout"] != test.output.Stdout || raw["stderr"] != test.output.Stderr ||
			raw["exit_code"] != float64(test.output.ExitCode) || raw["truncated"] != test.output.Truncated {
			t.Fatalf("%s raw %v", test.command, raw)
		}
		testutil.Check(t, os.RemoveAll(filepath.Dir(reference)))
		if len(environment.Operations()) != 1 {
			t.Fatal("unexpected operation count")
		}
		switch test.command {
		case "true":
			if !strings.Contains(text, "exit_code: 0") || strings.Contains(text, "Reduced ") {
				t.Fatal(text)
			}
		case "pytest -q":
			if strings.Contains(text, "\x1b") || strings.Contains(text, "\r") || !strings.Contains(text, "Reduced ") || !strings.Contains(text, "2 failed") {
				t.Fatalf("%q", text)
			}
		default:
			if test.output.ExitCode != 0 {
				for _, want := range []string{"exit_code: 7", "truncated: true", "tail-marker", "Full output: /output/private-log"} {
					if !strings.Contains(text, want) {
						t.Fatalf("missing %q in %s", want, text)
					}
				}
			} else {
				if len(text) >= 60*1024 || strings.Contains(text, "huge-start") || !strings.Contains(text, "huge-end") || strings.Contains(text, "Reduced ") {
					t.Fatalf("huge output len %d start? %v", len(text), strings.Contains(text, "huge-start"))
				}
			}
		}
	}
}

func TestCaptureFailureReportsLimitation(t *testing.T) {
	missing := filepath.Join(t.TempDir(), "missing-capture-root")
	shell := Builtins()[3]
	for _, test := range []struct {
		command  string
		exitCode int
		stdout   string
		stderr   string
		success  bool
		status   string
	}{
		{"fixture", 0, "visible-out\n", "visible-err\n", true, "status: ok"},
		{"rg needle file", 1, "", "", true, "status: no_match"},
		{"fixture", 7, "failed-out\n", "boom\n", false, "status: failed"},
	} {
		environment := &sandbox.FakeEnvironment{
			Outputs:     []sandbox.Output{{Stdout: test.stdout, Stderr: test.stderr, ExitCode: test.exitCode}},
			CaptureHost: missing, CaptureInside: "/output",
		}
		text, err := shell.Execute(context.Background(), []byte(`{"command":`+jsonString(test.command)+`}`), environment)
		if test.success {
			if err != nil {
				t.Fatalf("%s: %v", test.command, err)
			}
		} else {
			if err == nil {
				t.Fatalf("%s expected failure", test.command)
			}
			text = err.Error()
		}
		for _, want := range []string{test.status, "exit_code: " + intText(test.exitCode), "Private raw capture unavailable; output was not changed"} {
			if !strings.Contains(text, want) {
				t.Fatalf("missing %q in %s", want, text)
			}
		}
		if test.stdout != "" && !strings.Contains(text, test.stdout) {
			t.Fatalf("missing stdout in %s", text)
		}
		if test.stderr != "" && !strings.Contains(text, test.stderr) {
			t.Fatalf("missing stderr in %s", text)
		}
		if strings.Contains(text, "Private raw capture:") || strings.Contains(text, "Reduced ") {
			t.Fatal(text)
		}
		if len(environment.Operations()) != 1 {
			t.Fatal("operation count")
		}
		if _, err := os.Stat(missing); err == nil {
			t.Fatal("failed capture created storage")
		}
	}
}

func TestExpiredCaptureDoesNotRerun(t *testing.T) {
	workspace := t.TempDir()
	captures := t.TempDir()
	environment := directCaptureEnvironment(t, workspace, captures, false)
	tools := Builtins()
	text := mustCall(t, tools, environment, "bash", `{"command":"printf 'once\n' >> counter; printf captured-value"}`)
	reference := captureReferenceFromOutput(t, text)
	checkRaw(t, text, sandbox.Output{Stdout: "captured-value"})
	testutil.Check(t, os.RemoveAll(filepath.Dir(reference)))
	_, err := call(t, tools, environment, "read", `{"path":`+jsonString(reference)+`}`)
	if err == nil || !strings.Contains(err.Error(), "unavailable or expired") || !strings.Contains(err.Error(), "not rerun") {
		t.Fatalf("expired capture error %v", err)
	}
	if got := readFile(t, workspace, "counter"); got != "once\n" {
		t.Fatalf("counter %q", got)
	}
}

func TestTimeoutAndCancellationEvidenceAndCleanup(t *testing.T) {
	workspace := t.TempDir()
	captures := t.TempDir()
	environment := directCaptureEnvironment(t, workspace, captures, false)
	shell := Builtins()[3]
	_, err := shell.Execute(context.Background(), []byte(`{"command":"printf 'once\n' >> counter; printf 'before-timeout\n'; printf 'diagnostic\n' >&2; sleep 10","timeout_ms":200}`), environment)
	if err == nil {
		t.Fatal("timeout succeeded")
	}
	for _, want := range []string{"command deadline exceeded", "process group terminated", "command was not retried", "Full output:", "before-timeout", "diagnostic"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing timeout evidence %q in %v", want, err)
		}
	}
	full := ""
	if _, after, found := strings.Cut(err.Error(), "Full output: "); found {
		full, _, _ = strings.Cut(after, " (private")
	}
	if !strings.HasPrefix(full, captures) {
		t.Fatalf("full path %q not under %q", full, captures)
	}
	if data, _ := os.ReadFile(filepath.Join(full, "stdout")); !strings.Contains(string(data), "before-timeout") {
		t.Fatal("missing stdout evidence")
	}
	if data, _ := os.ReadFile(filepath.Join(full, "stderr")); !strings.Contains(string(data), "diagnostic") {
		t.Fatal("missing stderr evidence")
	}
	if readFile(t, workspace, "counter") != "once\n" {
		t.Fatal("command reran")
	}
	before, _ := os.ReadDir(captures)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		_, err := shell.Execute(ctx, []byte(`{"command":"printf 'started\n' > cancel-marker; sleep 10; printf 'forbidden\n' > after-cancel"}`), environment)
		done <- err
	}()
	marker := filepath.Join(workspace, "cancel-marker")
	for range 200 {
		if _, err := os.Stat(marker); err == nil {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	if _, err := os.Stat(marker); err != nil {
		t.Fatal("command did not start")
	}
	cancel()
	result := <-done
	if !errors.Is(result, sandbox.ErrCancelled) {
		t.Fatalf("cancel result %v", result)
	}
	time.Sleep(100 * time.Millisecond)
	if _, err := os.Stat(filepath.Join(workspace, "after-cancel")); err == nil {
		t.Fatal("after-cancel exists")
	}
	after, _ := os.ReadDir(captures)
	if len(after) != len(before) {
		t.Fatalf("capture count changed %d -> %d", len(before), len(after))
	}
}
