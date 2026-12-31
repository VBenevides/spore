package tools

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestAutoReadEditErrors(t *testing.T) {
	for _, test := range []struct {
		name        string
		content     string
		oldText     string
		newText     string
		must        []string
		wantContent string
	}{
		{"ambiguous", "same\nsame\nother\n", "same", "changed", []string{"exactly once", "Read-Range: 1-3", `"file"`}, "same\nsame\nother\n"},
		{"missing", "alpha\nbeta\ngamma\n", "missing", "replacement", []string{"old_text", "Read-Range: 1-3", "Retry"}, "alpha\nbeta\ngamma\n"},
	} {
		root := t.TempDir()
		writeFile(t, root, "file", test.content)
		environment := testEnvironment(t, root)
		tools := Builtins()
		_, err := call(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":%q,"new_text":%q}`, test.oldText, test.newText))
		if err == nil {
			t.Fatalf("%s edit succeeded", test.name)
		}
		for _, want := range test.must {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("%s: missing %q in %v", test.name, want, err)
			}
		}
		if got := readFile(t, root, "file"); got != test.wantContent {
			t.Errorf("%s changed file: %q", test.name, got)
		}
	}
}

func TestAutoReadEditLargeFileGuidance(t *testing.T) {
	var lines strings.Builder
	for line := 1; line <= 2500; line++ {
		fmt.Fprintf(&lines, "line %d\n", line)
	}
	content := lines.String()
	root := t.TempDir()
	writeFile(t, root, "file", content)
	environment := testEnvironment(t, root)
	_, err := call(t, Builtins(), environment, "edit", `{"path":"file","old_text":"line 100\n","new_text":"LINE 100\n"}`)
	if err == nil {
		t.Fatal("edit succeeded")
	}
	for _, want := range []string{"automatic read was truncated", "truncated", "Read-Range: 1-", "`read`"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
	if readFile(t, root, "file") != content {
		t.Fatal("file changed")
	}

	var bytes strings.Builder
	for line := 0; line < 1000; line++ {
		fmt.Fprintf(&bytes, "line-%04d-%s\n", line, strings.Repeat("x", 40))
	}
	content = bytes.String()
	if len(content) <= 32000 || strings.Count(content, "\n") >= 2000 {
		t.Fatal("fixture must exceed only the read byte limit")
	}
	writeFile(t, root, "file", content)
	_, err = call(t, Builtins(), environment, "edit", `{"path":"file","old_text":"line-0005-","new_text":"LINE-0005-"}`)
	if err == nil || !strings.Contains(err.Error(), "automatic read was truncated") ||
		!strings.Contains(err.Error(), "Read-Range: 1-") || !strings.Contains(err.Error(), "`read`") {
		t.Fatalf("byte limit error %v", err)
	}
	if readFile(t, root, "file") != content {
		t.Fatal("file changed after byte limit")
	}
}

type readOnceEnv struct {
	inner sandbox.Environment
	reads int
}

func (r *readOnceEnv) Isolation() sandbox.Isolation { return r.inner.Isolation() }
func (r *readOnceEnv) Workspace() string            { return r.inner.Workspace() }
func (r *readOnceEnv) CaptureDirectory() (string, string) {
	return r.inner.CaptureDirectory()
}
func (r *readOnceEnv) Quota() sandbox.QuotaReport { return r.inner.Quota() }
func (r *readOnceEnv) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return r.inner.CodeSession(runtime)
}
func (r *readOnceEnv) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpRead {
		r.reads++
		if r.reads > 1 {
			return sandbox.Output{}, &sandbox.Error{Kind: sandbox.KindDenied, Message: "no further reads"}
		}
	}
	return r.inner.Execute(ctx, operation)
}
func (r *readOnceEnv) Shutdown() error { return r.inner.Shutdown() }

func TestAutomaticReceiptNotRestoredAfterFailedEdit(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "same\nsame\nother\n")
	inner := testEnvironment(t, root)
	environment := &readOnceEnv{inner: inner}
	edit := Builtins()[2]
	args := []byte(`{"path":"file","old_text":"same","new_text":"changed"}`)
	_, err := edit.Execute(context.Background(), args, environment)
	if err == nil || !strings.Contains(err.Error(), "exactly once") {
		t.Fatalf("first error %v", err)
	}
	assertEditContents(t, root, "same\nsame\nother\n")
	_, err = edit.Execute(context.Background(), args, environment)
	if err == nil || !strings.Contains(err.Error(), "automatic read failed") || !strings.Contains(err.Error(), "no further reads") {
		t.Fatalf("second error %v", err)
	}
	if readFile(t, root, "file") != "same\nsame\nother\n" {
		t.Fatal("file changed")
	}
}

type mutateAfterReadEnv struct {
	inner       sandbox.Environment
	root        string
	replacement string
}

func (m *mutateAfterReadEnv) Isolation() sandbox.Isolation { return m.inner.Isolation() }
func (m *mutateAfterReadEnv) Workspace() string            { return m.inner.Workspace() }
func (m *mutateAfterReadEnv) CaptureDirectory() (string, string) {
	return m.inner.CaptureDirectory()
}
func (m *mutateAfterReadEnv) Quota() sandbox.QuotaReport { return m.inner.Quota() }
func (m *mutateAfterReadEnv) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return m.inner.CodeSession(runtime)
}
func (m *mutateAfterReadEnv) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	output, err := m.inner.Execute(ctx, operation)
	if operation.Kind == sandbox.OpRead {
		err = errors.Join(err, os.WriteFile(filepath.Join(m.root, "file"), []byte(m.replacement), 0o600))
	}
	return output, err
}
func (m *mutateAfterReadEnv) Shutdown() error { return m.inner.Shutdown() }

func TestFileChangedAfterInternalReadRejectsStale(t *testing.T) {
	const original = "original one\noriginal two\noriginal three\n"
	const replacement = "replacement one\nreplacement two\nreplacement three\n"
	root := t.TempDir()
	writeFile(t, root, "file", original)
	inner := testEnvironment(t, root)
	environment := &mutateAfterReadEnv{inner: inner, root: root, replacement: replacement}
	_, err := Builtins()[2].Execute(context.Background(), []byte(`{"path":"file","old_text":"original one","new_text":"changed"}`), environment)
	if err == nil || !strings.Contains(err.Error(), "file version changed") {
		t.Fatalf("error %v", err)
	}
	if got := readFile(t, root, "file"); got != replacement {
		t.Fatal(got)
	}
}

func TestEmptyFileEditWithoutPriorReadAndMultiFileEdits(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "")
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"created\n"}`)
	if readFile(t, root, "file") != "created\n" {
		t.Fatal("empty edit failed")
	}

	root = t.TempDir()
	for _, name := range []string{"a", "b", "c"} {
		writeFile(t, root, name, "one\ntwo\n")
	}
	environment = testEnvironment(t, root)
	tools = Builtins()
	var files []string
	for index := 0; index < 16; index++ {
		path := fmt.Sprintf("boundary-%d", index)
		writeFile(t, root, path, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n")
		mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":%q}`, path))
		files = append(files, fmt.Sprintf(`{"path":%q,"edits":[{"old_text":"alpha","new_text":"α"},{"old_text":"beta","new_text":"β"},{"old_text":"gamma","new_text":"γ"},{"old_text":"delta","new_text":"δ"}]}`, path))
	}
	mustCall(t, tools, environment, "edit", `{"files":[`+strings.Join(files, ",")+`]}`)
	for index := 0; index < 16; index++ {
		if got := readFile(t, root, fmt.Sprintf("boundary-%d", index)); got != "α\r\nβ\r\nγ\r\nδ\r\n" {
			t.Fatalf("boundary %d: %q", index, got)
		}
	}
	writeFile(t, root, "empty", "")
	mustCall(t, tools, environment, "read", `{"path":"empty"}`)
	mustCall(t, tools, environment, "edit", `{"files":[{"path":"empty","old_text":"","new_text":"🦀\n"}]}`)
	if readFile(t, root, "empty") != "🦀\n" {
		t.Fatal("empty batch failed")
	}

	// Reject readonly/symlink final path without writing first path.
	for _, link := range []bool{false, true} {
		root := t.TempDir()
		for _, name := range []string{"a", "b", "c"} {
			writeFile(t, root, name, "one\ntwo\n")
		}
		environment := testEnvironment(t, root)
		tools := Builtins()
		for _, path := range []string{"a", "b"} {
			mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":%q}`, path))
		}
		if link {
			testutil.Check(t, os.Remove(filepath.Join(root, "b")))
			testutil.Check(t, os.Symlink(filepath.Join(root, "c"), filepath.Join(root, "b")))
		} else {
			testutil.Check(t, os.Chmod(filepath.Join(root, "b"), 0o444))
		}
		if _, err := call(t, tools, environment, "edit", `{"files":[{"path":"a","old_text":"one","new_text":"ONE"},{"path":"b","old_text":"one","new_text":"ONE"}]}`); err == nil {
			t.Fatalf("link=%v edit succeeded", link)
		}
		if readFile(t, root, "a") != "one\ntwo\n" || readFile(t, root, "b") != "one\ntwo\n" {
			t.Fatalf("link=%v files changed", link)
		}
		testutil.Check(t, os.Chmod(filepath.Join(root, "b"), 0o600))
	}

	// Preflight errors keep receipts usable.
	root = t.TempDir()
	for _, name := range []string{"a", "b"} {
		writeFile(t, root, name, "one\ntwo\n")
	}
	environment = testEnvironment(t, root)
	tools = Builtins()
	for _, path := range []string{"a", "b"} {
		mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":%q,"limit":1}`, path))
	}
	for _, bad := range []string{
		`{"path":"b","old_text":"missing","new_text":"x"}`,
		`{"path":"b","old_text":"two","new_text":"x"}`,
		`{"path":"b","edits":[{"old_text":"one","new_text":"x"},{"old_text":"on","new_text":"y"}]}`,
		`{"path":"b","old_text":"o","new_text":"x"}`,
		`{"path":"missing","old_text":"one","new_text":"x"}`,
		`{"path":"./a","old_text":"one","new_text":"x"}`,
		`{"path":"b","old_text":"one"}`,
		`{"path":"b","old_text":"one","new_text":"x","expected_sha256":"injected"}`,
	} {
		if _, err := call(t, tools, environment, "edit", `{"files":[{"path":"a","old_text":"one","new_text":"ONE"},`+bad+`]}`); err == nil {
			t.Fatalf("bad entry accepted: %s", bad)
		}
		if readFile(t, root, "a") != "one\ntwo\n" || readFile(t, root, "b") != "one\ntwo\n" {
			t.Fatalf("files changed after %s", bad)
		}
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"a","old_text":"two","new_text":"TWO"}`); err == nil || !strings.Contains(err.Error(), "outside") {
		t.Fatalf("narrow receipt error %v", err)
	}
	mustCall(t, tools, environment, "edit", `{"path":"a","old_text":"one","new_text":"ONE"}`)

	for _, args := range []string{
		`{"files":[]}`,
		`{"files":{}}`,
		`{"files":[{"path":"a","old_text":"one","new_text":"x"}],"path":"b"}`,
		`{"files":[` + strings.Repeat(`{"path":"a","old_text":"one","new_text":"x"},`, 16) + `{"path":"a","old_text":"one","new_text":"x"}]}`,
		`{"files":[{"path":"a","edits":[` + strings.Repeat(`{"old_text":"one","new_text":"x"},`, 64) + `{"old_text":"one","new_text":"x"}]}]}`,
	} {
		if _, err := call(t, tools, environment, "edit", args); err == nil {
			t.Fatalf("invalid batch accepted: %s", args)
		}
		if readFile(t, root, "a") != "ONE\ntwo\n" {
			t.Fatalf("invalid batch changed a: %s", args)
		}
	}

	// E1: batch applies every file and preserves followup receipts.
	root = t.TempDir()
	for _, name := range []string{"a", "b"} {
		writeFile(t, root, name, "one\ntwo\n")
	}
	environment = testEnvironment(t, root)
	tools = Builtins()
	for _, path := range []string{"a", "b"} {
		mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":%q}`, path))
	}
	result := mustCall(t, tools, environment, "edit", `{"files":[{"path":"a","old_text":"one","new_text":"ONE\ninserted"},{"path":"b","old_text":"one","new_text":"ONE"}]}`)
	if !strings.Contains(result, "File-Index: 1") || !strings.Contains(result, "2: inserted") {
		t.Fatal(result)
	}
	for _, path := range []string{"a", "b"} {
		mustCall(t, tools, environment, "edit", fmt.Sprintf(`{"path":%q,"old_text":"two","new_text":"TWO"}`, path))
	}
	if readFile(t, root, "a") != "ONE\ninserted\nTWO\n" || readFile(t, root, "b") != "ONE\nTWO\n" {
		t.Fatal("followup edits failed")
	}

	// E2: edits array applies every hunk in order.
	root = t.TempDir()
	writeFile(t, root, "a", "one\ntwo\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"a"}`)
	result = mustCall(t, tools, environment, "edit", `{"path":"a","edits":[{"old_text":"one","new_text":"ONE"},{"old_text":"two","new_text":"TWO"}]}`)
	if !strings.Contains(result, "1: ONE") || readFile(t, root, "a") != "ONE\nTWO\n" {
		t.Fatal(result)
	}

	// E4: script write leaves no edit receipt.
	root = t.TempDir()
	writeFile(t, root, "a", "one\ntwo\n")
	writeFile(t, root, "b", "one\ntwo\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	output := mustCall(t, tools, environment, "bash", `{"command":"printf 'alpha\n' > a && printf 'beta\n' > b"}`)
	if readFile(t, root, "a") != "alpha\n" || readFile(t, root, "b") != "beta\n" || strings.Contains(output, "recorded edit receipt") {
		t.Fatal(output)
	}

	// E3: stale read range refuses edit.
	root = t.TempDir()
	writeFile(t, root, "a", "one\ntwo\n")
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"a"}`)
	writeFile(t, root, "a", "one\ntwo\nthree\n")
	_, err := call(t, tools, environment, "edit", `{"path":"a","old_text":"two","new_text":"TWO"}`)
	if err == nil || (!strings.Contains(err.Error(), "stale") && !strings.Contains(err.Error(), "changed")) {
		t.Fatalf("stale error %v", err)
	}
	if readFile(t, root, "a") != "one\ntwo\nthree\n" {
		t.Fatal("stale edit changed file")
	}

	// Preflight failure names path and hunk and keeps receipts.
	root = t.TempDir()
	for _, name := range []string{"a", "b"} {
		writeFile(t, root, name, "one\ntwo\n")
	}
	environment = testEnvironment(t, root)
	tools = Builtins()
	mustCall(t, tools, environment, "read", `{"path":"a"}`)
	mustCall(t, tools, environment, "read", `{"path":"b","limit":1}`)
	_, err = call(t, tools, environment, "edit", `{"files":[{"path":"a","old_text":"one","new_text":"ONE"},{"path":"b","edits":[{"old_text":"one","new_text":"ONE"},{"old_text":"two","new_text":"TWO"}]}]}`)
	if err == nil {
		t.Fatal("preflight error missing")
	}
	for _, want := range []string{"Preflight failed", `"b"`, "edit 2 of 2", "outside"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
	if readFile(t, root, "a") != "one\ntwo\n" || readFile(t, root, "b") != "one\ntwo\n" {
		t.Fatal("preflight changed files")
	}
	mustCall(t, tools, environment, "edit", `{"path":"a","old_text":"one","new_text":"ONE"}`)
	if readFile(t, root, "a") != "ONE\ntwo\n" {
		t.Fatal("receipt not usable")
	}

	// Cancelled preflight writes nothing and keeps receipts.
	root = t.TempDir()
	for _, name := range []string{"a", "b"} {
		writeFile(t, root, name, "one\ntwo\n")
	}
	environment = testEnvironment(t, root)
	tools = Builtins()
	for _, path := range []string{"a", "b"} {
		mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":%q}`, path))
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := tools[2].Execute(ctx, []byte(`{"files":[{"path":"a","old_text":"one","new_text":"ONE"},{"path":"b","old_text":"one","new_text":"ONE"}]}`), environment); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatalf("cancel error %v", err)
	}
	if readFile(t, root, "a") != "one\ntwo\n" || readFile(t, root, "b") != "one\ntwo\n" {
		t.Fatal("cancelled batch changed files")
	}
	mustCall(t, tools, environment, "edit", `{"path":"a","old_text":"one","new_text":"ONE"}`)
	if readFile(t, root, "a") != "ONE\ntwo\n" {
		t.Fatal("cancelled batch lost the original receipt")
	}
}
