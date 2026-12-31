package tools

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
)

func TestChangedLineCountsPreserveRangesNotGaps(t *testing.T) {
	for _, test := range []struct{ old, new string }{
		{"line 001\n", "inserted\nline 001\n"},
		{"line 001\n", ""},
		{"line 001\n", "joined"},
	} {
		root := t.TempDir()
		var content strings.Builder
		for line := 1; line <= 100; line++ {
			fmt.Fprintf(&content, "line %03d\n", line)
		}
		writeFile(t, root, "file", content.String())
		environment := testEnvironment(t, root)
		tools := Builtins()
		for _, offset := range []int{1, 90} {
			mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":"file","offset":%d,"limit":1}`, offset))
		}
		mustCall(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":%s,"new_text":%s}`, jsonString(test.old), jsonString(test.new)))
		_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"line 050","new_text":"unread"}`)
		if err == nil || !strings.Contains(err.Error(), "outside") {
			t.Fatalf("%q -> %q gap error %v", test.old, test.new, err)
		}
		mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 090","new_text":"NINETY"}`)
	}
}

type externalChangeEnv struct {
	inner sandbox.Environment
	root  string
}

func (e *externalChangeEnv) Isolation() sandbox.Isolation { return e.inner.Isolation() }
func (e *externalChangeEnv) Workspace() string            { return e.inner.Workspace() }
func (e *externalChangeEnv) CaptureDirectory() (string, string) {
	return e.inner.CaptureDirectory()
}
func (e *externalChangeEnv) Quota() sandbox.QuotaReport { return e.inner.Quota() }
func (e *externalChangeEnv) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return e.inner.CodeSession(runtime)
}
func (e *externalChangeEnv) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	output, err := e.inner.Execute(ctx, operation)
	if err == nil && operation.Kind == sandbox.OpVerifiedEdit && output.ExitCode == 0 {
		err = os.WriteFile(filepath.Join(e.root, "file"), []byte("ONE\ntwo\nexternal\n"), 0o600)
	}
	return output, err
}
func (e *externalChangeEnv) Shutdown() error { return e.inner.Shutdown() }

func TestPostCommitExternalChangeRejectsOldAuthorization(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	inner := testEnvironment(t, root)
	environment := &externalChangeEnv{inner: inner, root: root}
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"one","new_text":"ONE"}`)
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if err == nil || !strings.Contains(err.Error(), "file version changed") {
		t.Fatalf("external change error %v", err)
	}
}

func TestMultipleLengthChangingHunksRebaseRanges(t *testing.T) {
	root := t.TempDir()
	var content strings.Builder
	for line := 1; line <= 12; line++ {
		fmt.Fprintf(&content, "line %02d\n", line)
	}
	writeFile(t, root, "file", content.String())
	environment := testEnvironment(t, root)
	tools := Builtins()
	for _, pair := range [][2]int{{1, 2}, {8, 5}} {
		mustCall(t, tools, environment, "read", fmt.Sprintf(`{"path":"file","offset":%d,"limit":%d}`, pair[0], pair[1]))
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"line 01","new_text":"line 01\ninserted"},{"old_text":"line 09\nline 10\nline 11\nline 12","new_text":"line 09\nline 12"}]}`)
	if readFile(t, root, "file") != "line 01\ninserted\nline 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nline 12\n" {
		t.Fatal("rebase batch failed")
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 02","new_text":"LINE 02"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"inserted","new_text":"INSERTED"}`)
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"line 07","new_text":"LINE 07"}`)
	if err == nil || !strings.Contains(err.Error(), "outside") {
		t.Fatalf("unread gap error %v", err)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 12","new_text":"LINE 12"}`)
	if readFile(t, root, "file") != "line 01\nINSERTED\nLINE 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nLINE 12\n" {
		t.Fatal("followup failed")
	}
}

func TestOmittedChangedPreviewDoesNotAuthorizeHiddenLines(t *testing.T) {
	root := t.TempDir()
	var content strings.Builder
	for line := 1; line <= 30; line++ {
		fmt.Fprintf(&content, "line %02d\n", line)
	}
	writeFile(t, root, "file", content.String())
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	var hidden strings.Builder
	for line := 1; line <= 400; line++ {
		fmt.Fprintf(&hidden, "new line %03d %s\n", line, strings.Repeat("x", 80))
	}
	hidden.WriteString("HIDDEN_MARKER")
	mustCall(t, tools, environment, "edit", fmt.Sprintf(`{"path":"file","old_text":"line 02","new_text":%s}`, jsonString(hidden.String())))
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"HIDDEN_MARKER","new_text":"changed"}`)
	if err == nil || !strings.Contains(err.Error(), "outside") {
		t.Fatalf("hidden marker error %v", err)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"line 29\n","new_text":"LINE 29\n"}`)
	if !strings.Contains(readFile(t, root, "file"), "LINE 29") {
		t.Fatal("tail was not carried")
	}
}

func TestEmptyFileFillAndEOFEditCarry(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if !strings.Contains(output, "Read-Range: 1-0") {
		t.Fatal(output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"hello"}`)
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"hello","new_text":"hello\nworld"}`)
	if readFile(t, root, "file") != "hello\nworld" {
		t.Fatal("EOF edit carry failed")
	}
}

type cancelNextEditEnv struct {
	inner      sandbox.Environment
	cancelNext atomic.Bool
}

func (c *cancelNextEditEnv) Isolation() sandbox.Isolation { return c.inner.Isolation() }
func (c *cancelNextEditEnv) Workspace() string            { return c.inner.Workspace() }
func (c *cancelNextEditEnv) CaptureDirectory() (string, string) {
	return c.inner.CaptureDirectory()
}
func (c *cancelNextEditEnv) Quota() sandbox.QuotaReport { return c.inner.Quota() }
func (c *cancelNextEditEnv) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return c.inner.CodeSession(runtime)
}
func (c *cancelNextEditEnv) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpVerifiedEdit && c.cancelNext.Swap(false) {
		return sandbox.Output{}, sandbox.ErrCancelled
	}
	return c.inner.Execute(ctx, operation)
}
func (c *cancelNextEditEnv) Shutdown() error { return c.inner.Shutdown() }

func TestCancelledEditRestoresReceipt(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "one\ntwo\nthree\n")
	inner := testEnvironment(t, root)
	environment := &cancelNextEditEnv{inner: inner}
	environment.cancelNext.Store(true)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatalf("cancel error %v", err)
	}
	if readFile(t, root, "file") != "one\ntwo\nthree\n" {
		t.Fatal("cancelled edit changed file")
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"two","new_text":"TWO"}`)
	if readFile(t, root, "file") != "one\nTWO\nthree\n" {
		t.Fatal("restored receipt edit failed")
	}
}
