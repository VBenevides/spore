package tools

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestEditRecoveryLifecycle(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if !strings.Contains(output, "Read-Range: 1-3") {
		t.Fatal(output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"one","new_text":"ONE"}`)
	writeFile(t, root, "file", "ONE\ntwo\nthree\nfour\n")
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if err == nil || !strings.Contains(err.Error(), "file version changed") {
		t.Fatalf("external change error %v", err)
	}
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if readFile(t, root, "file") != "ONE\nTWO\nthree\nfour\n" {
		t.Fatal("edit after reread failed")
	}
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"three","new_text":"THREE"}`)
	if readFile(t, root, "file") != "ONE\nTWO\nTHREE\nfour\n" {
		t.Fatal("second carry edit failed")
	}

	root = t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"missing","new_text":"replacement"}`)
	if err == nil {
		t.Fatal("missing edit succeeded")
	}
	for _, want := range []string{"edit text was not found", `"file"`, "file version is unchanged", "did not match the last read range", "Read-Range: 1-3", "Retry"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
	if readFile(t, root, "file") != "alpha\nbeta\ngamma\n" {
		t.Fatal("missing edit changed file")
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"beta","new_text":"BETA"}`)
	assertEditContents(t, root, "alpha\nBETA\ngamma\n")

	// stale version rejects retries until reread
	root = t.TempDir()
	writeFile(t, root, "file", "one\ntwo\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	writeFile(t, root, "file", "one\nchanged\n")
	_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if err == nil || !strings.Contains(err.Error(), "file version changed") || !strings.Contains(err.Error(), `"file"`) {
		t.Fatalf("stale error %v", err)
	}
	assertEditContents(t, root, "one\nchanged\n")
	_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"changed","new_text":"CHANGED"}`)
	if err == nil || !strings.Contains(err.Error(), "file version changed") {
		t.Fatalf("stale retry error %v", err)
	}
	assertEditContents(t, root, "one\nchanged\n")
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"changed","new_text":"CHANGED"}`)
	assertEditContents(t, root, "one\nCHANGED\n")

	// outside read range rejects and permits reread
	root = t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	output = mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":1}`)
	if !strings.Contains(output, "Read-Range: 1-1") {
		t.Fatal(output)
	}
	for range 2 {
		_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"three","new_text":"THREE"}`)
		if err == nil || !strings.Contains(err.Error(), "outside the last authorized read range") ||
			!strings.Contains(err.Error(), "Read-Range: 1-1") || !strings.Contains(err.Error(), `"file"`) {
			t.Fatalf("outside error %v", err)
		}
	}
	assertEditContents(t, root, "one\ntwo\nthree\n")
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"three","new_text":"THREE"}`)
	assertEditContents(t, root, "one\ntwo\nTHREE\n")

	// ambiguous match retries with more context
	root = t.TempDir()
	writeFile(t, root, "file", "same same\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	for range 2 {
		_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"same","new_text":"bad"}`)
		if err == nil || !strings.Contains(err.Error(), "exactly once") || !strings.Contains(err.Error(), `"file"`) {
			t.Fatalf("ambiguous error %v", err)
		}
	}
	assertEditContents(t, root, "same same\n")
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"same same","new_text":"unique"}`)
	if readFile(t, root, "file") != "unique\n" {
		t.Fatal("ambiguous retry failed")
	}

	// missing receipt error names read tool
	root = t.TempDir()
	writeFile(t, root, "file", "one\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	_, err = call(t, tools, environment, "edit", `{"path":"missing","old_text":"one","new_text":"ONE"}`)
	if err == nil {
		t.Fatal("missing file edit succeeded")
	}
	for _, want := range []string{"read receipt missing", `"missing"`, "automatic read failed", "`read`", "required read range", "Read-Range: 1-0"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
	assertEditContents(t, root, "one\n")
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"one","new_text":"ONE"}`)
	assertEditContents(t, root, "ONE\n")
}

type gateEnvironment struct {
	inner   sandbox.Environment
	block   bool
	started chan struct{}
	release chan struct{}
}

func (g *gateEnvironment) Isolation() sandbox.Isolation { return g.inner.Isolation() }
func (g *gateEnvironment) Workspace() string            { return g.inner.Workspace() }
func (g *gateEnvironment) CaptureDirectory() (string, string) {
	return g.inner.CaptureDirectory()
}
func (g *gateEnvironment) Quota() sandbox.QuotaReport { return g.inner.Quota() }
func (g *gateEnvironment) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return g.inner.CodeSession(runtime)
}
func (g *gateEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpVerifiedEdit && g.block {
		g.block = false
		close(g.started)
		select {
		case <-g.release:
		case <-ctx.Done():
			return sandbox.Output{}, sandbox.ErrCancelled
		}
	}
	return g.inner.Execute(ctx, operation)
}
func (g *gateEnvironment) Shutdown() error { return g.inner.Shutdown() }

func TestConcurrentReadPreventsFailedEditRestore(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	inner := testEnvironment(t, root)
	gate := &gateEnvironment{inner: inner, block: true, started: make(chan struct{}), release: make(chan struct{})}
	tools := Builtins()
	read, edit := tools[0], tools[2]
	output, err := read.Execute(context.Background(), []byte(`{"path":"file","offset":1,"limit":3}`), gate)
	if err != nil || !strings.Contains(output, "Read-Range: 1-3") {
		t.Fatalf("read %v %s", err, output)
	}
	done := make(chan error, 1)
	go func() {
		_, err := edit.Execute(context.Background(), []byte(`{"path":"file","old_text":"missing","new_text":"replacement"}`), gate)
		done <- err
	}()
	<-gate.started
	output, err = read.Execute(context.Background(), []byte(`{"path":"file","offset":1,"limit":1}`), gate)
	if err != nil || !strings.Contains(output, "Read-Range: 1-1") {
		t.Fatalf("concurrent read %v %s", err, output)
	}
	close(gate.release)
	err = <-done
	if err == nil || !strings.Contains(err.Error(), "edit text was not found") {
		t.Fatalf("edit error %v", err)
	}
	_, err = edit.Execute(context.Background(), []byte(`{"path":"file","old_text":"three","new_text":"THREE"}`), gate)
	if err == nil || !strings.Contains(err.Error(), "outside the last authorized read range") || !strings.Contains(err.Error(), "Read-Range: 1-1") {
		t.Fatalf("restored receipt error %v", err)
	}
	if readFile(t, root, "file") != "one\ntwo\nthree\n" {
		t.Fatal("file changed")
	}
	mustCall(t, tools, gate, "read", `{"path":"file","offset":1,"limit":3}`)
	mustCall(t, tools, gate, "edit", `{"path":"file","old_text":"three","new_text":"THREE"}`)
	if readFile(t, root, "file") != "one\ntwo\nTHREE\n" {
		t.Fatal("edit after reread failed")
	}
}

func TestBatchEditRecovery(t *testing.T) {
	// batch hunk outside span
	root := t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":1}`)
	if !strings.Contains(output, "Read-Range: 1-1") {
		t.Fatal(output)
	}
	_, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"alpha","new_text":"ALPHA"},{"old_text":"gamma","new_text":"GAMMA"}]}`)
	if err == nil {
		t.Fatal("outside batch succeeded")
	}
	for _, want := range []string{"edit 2 of 2", "Read-Range: 1-1", "match lines 3-3", "read 1-8"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}

	assertEditContents(t, root, "alpha\nbeta\ngamma\n")

	// validated before receipt consumed
	root = t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	for _, test := range []struct{ args, want string }{
		{`{"path":"file","edits":[],"old_text":"alpha","new_text":"x"}`, "not both"},
		{`{"path":"file","edits":[]}`, "must not be empty"},
		{`{"path":"file","edits":[{"old_text":"alpha"}]}`, "missing string field new_text"},
		{`{"path":"file","old_text":"alpha"}`, "missing new_text"},
		{`{"path":"file","target_path":"file","edits":[{"old_text":"alpha","new_text":"x"}]}`, "unknown field"},
	} {
		_, err := call(t, tools, environment, "edit", test.args)
		if err == nil || !strings.Contains(err.Error(), test.want) {
			t.Errorf("%s: %v", test.args, err)
		}
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"alpha","new_text":"ALPHA"}`)
	if readFile(t, root, "file") != "ALPHA\nbeta\n" {
		t.Fatal("receipt consumed by invalid forms")
	}

	// ambiguous and overlapping
	root = t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	_, err = call(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"a","new_text":"A"}]}`)
	if err == nil || !strings.Contains(err.Error(), "matches 5 times") {
		t.Fatalf("ambiguous batch %v", err)
	}
	_, err = call(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"alpha\nbeta","new_text":"x"},{"old_text":"beta","new_text":"y"}]}`)
	if err == nil || !strings.Contains(err.Error(), "overlaps") {
		t.Fatalf("overlap batch %v", err)
	}
	assertEditContents(t, root, "alpha\nbeta\ngamma\n")

	// two distinct read ranges in one batch and carried ranges across edits
	var content strings.Builder
	for line := 1; line <= 100; line++ {
		fmt.Fprintf(&content, "line %03d\n", line)
	}
	text := strings.Replace(content.String(), "line 002\n", "alpha\n", 1)
	text = strings.Replace(text, "line 099\n", "omega\n", 1)
	root = t.TempDir()
	writeFile(t, root, "file", text)
	environment = testEnvironment(t, root)
	tools = Builtins()
	first := mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":10}`)
	second := mustCall(t, tools, environment, "read", `{"path":"file","offset":90,"limit":11}`)
	if !strings.Contains(first, "Read-Range: 1-10") || !strings.Contains(second, "Read-Range: 90-100") {
		t.Fatal(first, second)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"alpha","new_text":"ALPHA"},{"old_text":"omega","new_text":"OMEGA"}]}`)
	changed := readFile(t, root, "file")
	if !strings.Contains(changed, "ALPHA\n") || !strings.Contains(changed, "OMEGA\n") || strings.Contains(changed, "alpha\n") || strings.Contains(changed, "omega\n") {
		t.Fatal(changed)
	}

	// carried ranges across separate edits without automatic reread
	root = t.TempDir()
	writeFile(t, root, "file", text)
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":10}`)
	mustCall(t, tools, environment, "read", `{"path":"file","offset":90,"limit":11}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"alpha","new_text":"ALPHA"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"omega","new_text":"OMEGA"}`)
	changed = readFile(t, root, "file")
	if !strings.Contains(changed, "ALPHA\n") || !strings.Contains(changed, "OMEGA\n") {
		t.Fatal(changed)
	}
}

func TestShellReadReceiptsAuthorizeAndTruncatedReadsDoNot(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "bash", `{"command":"cat file"}`)
	if !strings.Contains(output, `recorded edit receipt for "file" Read-Range: 1-3`) {
		t.Fatal(output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if readFile(t, root, "file") != "one\nTWO\nthree\n" {
		t.Fatal("shell receipt edit failed")
	}

	writeFile(t, root, "file", "one\ntwo\nthree\nfour\n")
	output = mustCall(t, tools, environment, "bash", `{"command":"cd . && sed -n '2,3p' file && echo done"}`)
	if !strings.Contains(output, `recorded edit receipt for "file" Read-Range: 2-3`) {
		t.Fatal(output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"two\nthree","new_text":"TWO\nTHREE"}`)
	if readFile(t, root, "file") != "one\nTWO\nTHREE\nfour\n" {
		t.Fatal("sed receipt edit failed")
	}

	// truncated shell read
	var rows strings.Builder
	for line := 1; line <= 3200; line++ {
		fmt.Fprintf(&rows, "row-%04d-%s\n", line, strings.Repeat("x", 80))
	}
	content := rows.String()
	root = t.TempDir()
	writeFile(t, root, "file", content)
	environment = testEnvironment(t, root)
	tools = Builtins()
	output = mustCall(t, tools, environment, "bash", `{"command":"cat file"}`)
	for _, want := range []string{"status: ok", "exit_code: 0", "truncated: true", "shell read output was truncated", "no edit receipts were recorded", "Full output:"} {
		if !strings.Contains(output, want) {
			t.Fatalf("missing %q in %s", want, output)
		}
	}
	if strings.Contains(output, "note: recorded edit receipt") || strings.Contains(output, "row-2100-") {
		t.Fatal(output)
	}
	var argumentLine string
	for _, line := range strings.Split(output, "\n") {
		if strings.HasPrefix(line, "  {") {
			argumentLine = strings.TrimSpace(line)
			break
		}
	}
	if argumentLine != `{"limit":2000,"offset":1,"path":"file"}` && argumentLine != `{"path":"file","offset":1,"limit":2000}` {
		// JSON key order in our deterministic output is sorted: check semantically.
		if !strings.Contains(argumentLine, `"path":"file"`) || !strings.Contains(argumentLine, `"offset":1`) || !strings.Contains(argumentLine, `"limit":2000`) {
			t.Fatalf("read arguments %q", argumentLine)
		}
	}
	rawPath := ""
	if after, found := strings.CutPrefix(output[strings.Index(output, "Full output: "):], "Full output: "); found {
		rawPath, _, _ = strings.Cut(after, " (private")
	}
	if rawPath == "" {
		t.Fatal("missing raw path")
	}
	data, err := os.ReadFile(filepath.Join(rawPath, "stdout"))
	if err != nil {
		t.Fatalf("read raw stdout: %v", err)
	}
	if string(data) != content {
		t.Fatal("raw stdout mismatch")
	}
	_, err = call(t, tools, environment, "edit", `{"path":"file","old_text":"row-2100-","new_text":"UPDATED-"}`)
	if err == nil || !strings.Contains(err.Error(), "automatic read was truncated") {
		t.Fatalf("truncated automatic edit error %v", err)
	}
	if readFile(t, root, "file") != content {
		t.Fatal("truncated edit changed file")
	}
	mustCall(t, tools, environment, "read", `{"path":"file","offset":2100,"limit":1}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"row-2100-","new_text":"UPDATED-"}`)
	if readFile(t, root, "file") != strings.Replace(content, "row-2100-", "UPDATED-", 1) {
		t.Fatal("explicit range edit failed")
	}
	testutil.Check(t, os.RemoveAll(rawPath))

	// pipelines and searches stay allowed without receipts
	root = t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	grep := mustCall(t, tools, environment, "bash", `{"command":"grep one file"}`)
	pipeline := mustCall(t, tools, environment, "bash", `{"command":"cat file | head -1"}`)
	if !strings.Contains(grep, "one") || strings.Contains(grep, "recorded edit receipt") ||
		!strings.Contains(pipeline, "one") || strings.Contains(pipeline, "recorded edit receipt") {
		t.Fatal(grep, pipeline)
	}
}

func TestAdjacentAndRelativeReceipts(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":3}`)
	mustCall(t, tools, environment, "read", `{"path":"file","offset":4,"limit":3}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 3\nline 4","new_text":"LINE 3\nLINE 4"}`)
	if readFile(t, root, "file") != "line 1\nline 2\nLINE 3\nLINE 4\nline 5\nline 6\n" {
		t.Fatal("adjacent merge failed")
	}
	mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":2}`)
	mustCall(t, tools, environment, "read", `{"path":"file","offset":2,"limit":2}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 1\nline 2\nLINE 3","new_text":"L1\nL2\nL3"}`)
	if readFile(t, root, "file") != "L1\nL2\nL3\nLINE 4\nline 5\nline 6\n" {
		t.Fatal("overlap merge failed")
	}
	root = t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	absolute := filepath.Join(root, "file")
	mustCall(t, tools, environment, "edit", fmt.Sprintf(`{"path":%q,"old_text":"two","new_text":"TWO"}`, absolute))
	if readFile(t, root, "file") != "one\nTWO\nthree\n" {
		t.Fatal("absolute edit failed")
	}
}

func TestEditHintsAndErrors(t *testing.T) {
	check := func(t *testing.T, content, old string, wants, notWants []string) string {
		t.Helper()
		root := t.TempDir()
		writeFile(t, root, "file", content)
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		_, err := call(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":%s,"new_text":"replacement"}`, jsonString(old)))
		if err == nil {
			t.Fatal("edit succeeded")
		}
		if !utf8.ValidString(err.Error()) {
			t.Error("edit hint split a UTF-8 character")
		}
		for _, want := range wants {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("missing %q in %v", want, err)
			}
		}
		for _, forbidden := range notWants {
			if strings.Contains(err.Error(), forbidden) {
				t.Errorf("unexpected %q in %v", forbidden, err)
			}
		}
		if got := readFile(t, root, "file"); got != content {
			t.Fatalf("file changed: %q", got)
		}
		return err.Error()
	}
	check(t, "fn alpha() {}\nfn beta() {}\nfn gamma() {}\n", "fn betx() {}\n",
		[]string{"edit text was not found", "nearest text in", "2 | fn beta() {}", "first difference at line 2", `"fn betx() {}"`}, nil)
	check(t, "fn main() {\n\tlet value = 1;\n}\n", "    let value = 1;",
		[]string{"only leading or trailing whitespace", "2 | \tlet value = 1;"}, nil)
	check(t, "alpha\nbeta\ngamma\n", "zzzzzzzzzz qqqqqqqqqq",
		[]string{"edit text was not found"}, []string{"nearest text", "first difference"})
	{
		root := t.TempDir()
		content := "one\ntwo\nsecret_marker_line = 1\nfour\n"
		writeFile(t, root, "file", content)
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":2}`)
		_, err := call(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":%s,"new_text":"replacement"}`, jsonString("secret_marker_line = 2")))
		if err == nil {
			t.Fatal("outside hint edit succeeded")
		}
		for _, want := range []string{"outside the authorized read range", "line 3", "read 1-8"} {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("missing %q in %v", want, err)
			}
		}
		if strings.Contains(err.Error(), "secret_marker_line") {
			t.Errorf("hint leaked outside line: %v", err)
		}
		if got := readFile(t, root, "file"); got != content {
			t.Fatal("file changed")
		}
	}
	check(t, "alpha\n  \nbeta\n", "     ",
		[]string{"edit text was not found"}, []string{"nearest text"})
	check(t, "first\r\ncafé au lait\r\nnaïve façade\r\nlast\r\n", "naïve facade",
		[]string{"3 | naïve façade", "first difference at line 3"}, nil)
	check(t, strings.Repeat("prefix é", 0)+"prefix "+strings.Repeat("é", 500)+"\nshort\n", "prefix "+strings.Repeat("é", 500)+"x",
		[]string{"…"}, []string{strings.Repeat("é", 300)})

	// empty old_text keeps message
	root := t.TempDir()
	writeFile(t, root, "file", "alpha\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"x"}`)
	if err == nil || !strings.Contains(err.Error(), "empty old_text") || strings.Contains(err.Error(), "nearest text") {
		t.Fatalf("empty old_text error %v", err)
	}

	// batch failure names entry and hint
	root = t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	_, err = call(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"alpha","new_text":"ALPHA"},{"old_text":"betx","new_text":"BETA"},{"old_text":"gamma","new_text":"GAMMA"}]}`)
	if err == nil || !strings.Contains(err.Error(), "edit 2 of 3") || !strings.Contains(err.Error(), "2 | beta") {
		t.Fatalf("batch hint error %v", err)
	}
	assertEditContents(t, root, "alpha\nbeta\ngamma\n")

	// symlink never leaks
	root = t.TempDir()
	writeFile(t, root, "file", "alpha\n")
	secret := filepath.Join(root, "secret.txt")
	testutil.Check(t, os.WriteFile(secret, []byte("private_marker_value = 1\n"), 0o600))
	testutil.Check(t, os.Symlink(secret, filepath.Join(root, "link")))
	environment = testEnvironment(t, root)
	tools = Builtins()
	_, err = call(t, tools, environment, "edit", `{"path":"link","old_text":"private_marker_value = 2","new_text":"x"}`)
	if err == nil || strings.Contains(err.Error(), "private_marker_value") || strings.Contains(err.Error(), "nearest text") {
		t.Fatalf("symlink hint error %v", err)
	}
	if readFile(t, root, "secret.txt") != "private_marker_value = 1\n" {
		t.Fatal("symlink target changed")
	}

	// large file hint is bounded and fast
	var big strings.Builder
	for index := 0; index < 50_000; index++ {
		fmt.Fprintf(&big, "line number %d of the generated file\n", index)
	}
	var old strings.Builder
	for index := 30_000; index < 30_040; index++ {
		fmt.Fprintf(&old, "line number %d of the generated fil\n", index)
	}
	root = t.TempDir()
	writeFile(t, root, "file", big.String())
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	started := time.Now()
	_, err = call(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":%s,"new_text":"x"}`, jsonString(old.String())))
	if err == nil || !strings.Contains(err.Error(), "nearest text") {
		t.Fatalf("large hint error %v", err)
	}
	if time.Since(started) > 10*time.Second {
		t.Fatalf("large hint slow: %s", time.Since(started))
	}
	shown := 0
	for _, line := range strings.Split(err.Error(), "\n") {
		if strings.Contains(line, " | ") {
			shown++
		}
	}
	if shown > 20 {
		t.Fatalf("too many hint lines %d", shown)
	}
	assertEditContents(t, root, big.String())
}

func jsonString(value string) string {
	var out strings.Builder
	out.WriteByte('"')
	for _, r := range value {
		switch r {
		case '\\':
			out.WriteString(`\\`)
		case '"':
			out.WriteString(`\"`)
		case '\n':
			out.WriteString(`\n`)
		case '\r':
			out.WriteString(`\r`)
		case '\t':
			out.WriteString(`\t`)
		default:
			out.WriteRune(r)
		}
	}
	out.WriteByte('"')
	return out.String()
}
