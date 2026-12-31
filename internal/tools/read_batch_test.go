package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestBatchReadsReceiptsAndDedup(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "alpha", "one\n二\ntriple\nfour\nfive\nsix\n")
	writeFile(t, root, "empty", "")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"files":[{"path":"alpha","offset":2,"limit":2},{"path":"alpha","offset":5,"limit":2},{"path":"empty"}]}`)
	for _, want := range []string{"Version: ", "Read-Range: 2-3", "Read-Range: 5-6", "Read-Range: 1-0", "二", "five", "=== [1] alpha ===", "=== [3] empty ==="} {
		if !strings.Contains(output, want) {
			t.Fatalf("missing %q in %s", want, output)
		}
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"alpha","old_text":"four","new_text":"FOUR"}`); err == nil {
		t.Fatal("hidden line authorized")
	}
	mustCall(t, tools, environment, "edit", `{"path":"alpha","old_text":"five","new_text":"FIVE"}`)
	mustCall(t, tools, environment, "edit", `{"path":"empty","old_text":"","new_text":"filled\n"}`)
	if got := readFile(t, root, "alpha"); got != "one\n二\ntriple\nfour\nFIVE\nsix\n" {
		t.Fatal(got)
	}
	if got := readFile(t, root, "empty"); got != "filled\n" {
		t.Fatal(got)
	}
	writeFile(t, root, "single", "sol\n")
	batch := mustCall(t, tools, environment, "read", `{"files":[{"path":"single"}]}`)
	if !strings.Contains(batch, "Read-Range: 1-1") {
		t.Fatal(batch)
	}
	mustCall(t, tools, environment, "edit", `{"path":"single","old_text":"sol","new_text":"SOL"}`)

	counting := &countingEnvironment{inner: environment}
	output = mustCall(t, tools, counting, "read", `{"files":[{"path":"single","offset":1,"limit":1},{"path":"single","offset":1,"limit":1},{"path":"single"}]}`)
	if counting.reads != 2 || strings.Count(output, "=== [") != 2 || !strings.Contains(output, "=== [2] single ===") {
		t.Fatalf("reads %d output %s", counting.reads, output)
	}
}

type countingEnvironment struct {
	inner sandbox.Environment
	reads int
}

func (c *countingEnvironment) Isolation() sandbox.Isolation { return c.inner.Isolation() }
func (c *countingEnvironment) Workspace() string            { return c.inner.Workspace() }
func (c *countingEnvironment) CaptureDirectory() (string, string) {
	return c.inner.CaptureDirectory()
}
func (c *countingEnvironment) Quota() sandbox.QuotaReport { return c.inner.Quota() }
func (c *countingEnvironment) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return c.inner.CodeSession(runtime)
}
func (c *countingEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpRead {
		c.reads++
	}
	return c.inner.Execute(ctx, operation)
}
func (c *countingEnvironment) Shutdown() error { return c.inner.Shutdown() }

func TestBatchReadValidation(t *testing.T) {
	var schema map[string]any
	if err := json.Unmarshal(Builtins()[0].Definition().Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	files := schema["properties"].(map[string]any)["files"].(map[string]any)
	if files["minItems"] != float64(1) || files["maxItems"] != float64(16) {
		t.Fatal(files)
	}
	fields := files["items"].(map[string]any)["properties"].(map[string]any)
	for _, field := range []string{"offset", "limit"} {
		if fields[field].(map[string]any)["minimum"] != float64(1) {
			t.Error("invalid lower bound", field, fields[field])
		}
	}
	for _, args := range []string{
		`{}`,
		`{"offset":1}`,
		`{"files":[]}`,
		`{"files":[` + strings.Repeat(`{"path":"f"},`, 16) + `{"path":"f16"}]}`,
		`{"files":[{"path":"a","limit":0}]}`,
		`{"files":[{"path":"a","offset":0}]}`,
		`{"files":[{"path":"a","extra":true}]}`,
		`{"path":"a","files":[{"path":"b"}]}`,
		`{"files":[{"path":"a"},{"path":"a","offset":2,"limit":1}],"extra":true}`,
		`{"files":"a"}`,
		`{"files":[{"offset":1}]}`,
	} {
		environment := &sandbox.FakeEnvironment{}
		if _, err := call(t, Builtins(), environment, "read", args); err == nil {
			t.Errorf("%s accepted", args)
		}
		if len(environment.Operations()) != 0 {
			t.Errorf("%s reached execution", args)
		}
	}
}

func TestBatchReadIsolatesErrorsAndBudget(t *testing.T) {
	outer := t.TempDir()
	workspace := filepath.Join(outer, "workspace")
	testutil.Check(t, os.Mkdir(workspace, 0o700))
	writeFile(t, workspace, "allowed", "permitted\n")
	writeFile(t, outer, "outside", "outside-secret\n")
	environment := testEnvironment(t, workspace)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"files":[{"path":"allowed"},{"path":"missing"},{"path":"../outside"}]}`)
	if !strings.Contains(output, "permitted") || strings.Contains(output, "outside-secret") ||
		!strings.Contains(output, "=== [2] missing ===") || !strings.Contains(output, "=== [3] ../outside ===") ||
		strings.Count(output, "error:") != 2 || !strings.Contains(output, "errors: 2") || !strings.Contains(output, "denied: true") {
		t.Fatal(output)
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"missing","old_text":"x","new_text":"y"}`); err == nil {
		t.Fatal("missing authorized")
	}
	mustCall(t, tools, environment, "edit", `{"path":"allowed","old_text":"permitted","new_text":"changed"}`)
	if got := readFile(t, workspace, "allowed"); got != "changed\n" {
		t.Fatal(got)
	}

	root := t.TempDir()
	var large strings.Builder
	for line := 1; line <= 1500; line++ {
		large.WriteString("large-line-")
		large.WriteString(pad4(line))
		large.WriteString("-")
		large.WriteString(strings.Repeat("x", 24))
		large.WriteByte('\n')
	}
	writeFile(t, root, "large", large.String())
	writeFile(t, root, "small", "small one\nsmall two\n")
	environment = testEnvironment(t, root)
	output = mustCall(t, tools, environment, "read", `{"files":[{"path":"large"},{"path":"small"}]}`)
	if len(output) > 50*1024 || !strings.Contains(output, "large-line-0001") ||
		!strings.Contains(output, "small one") || !strings.Contains(output, "small two") ||
		!strings.Contains(output, "truncated: true") || !strings.Contains(output, "continue: offset=") {
		t.Fatalf("budget output len %d: %s", len(output), output[:min(len(output), 300)])
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"large","old_text":"large-line-1400","new_text":"changed"}`); err == nil {
		t.Fatal("hidden budget line authorized")
	}
	if strings.Count(readFile(t, root, "large"), "\n") != 1500 {
		t.Fatal("large changed")
	}
	mustCall(t, tools, environment, "edit", `{"path":"large","old_text":"large-line-0001","new_text":"changed"}`)
	if !strings.HasPrefix(readFile(t, root, "large"), "changed-") {
		t.Fatal("visible edit failed")
	}
}

func pad4(value int) string {
	text := intText(value)
	for len(text) < 4 {
		text = "0" + text
	}
	return text
}

type documentReader struct {
	inner sandbox.Environment
}

func (d *documentReader) Isolation() sandbox.Isolation { return d.inner.Isolation() }
func (d *documentReader) Workspace() string            { return d.inner.Workspace() }
func (d *documentReader) CaptureDirectory() (string, string) {
	return d.inner.CaptureDirectory()
}
func (d *documentReader) Quota() sandbox.QuotaReport { return d.inner.Quota() }
func (d *documentReader) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return d.inner.CodeSession(runtime)
}
func (d *documentReader) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpRead && operation.Path == "doc.pdf" {
		return sandbox.Output{Stdout: "Document-Format: PDF\nSource-SHA256: " + strings.Repeat("a", 64) +
			"\nExtracted-Range: 1-2\nVersion: " + strings.Repeat("b", 64) + "\nRead-Range: 1-2000\n1: extracted\n"}, nil
	}
	return d.inner.Execute(ctx, operation)
}
func (d *documentReader) Shutdown() error { return d.inner.Shutdown() }

func TestBatchReadDocumentAndDirectory(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "source.txt", "source line\n")
	writeFile(t, root, "doc.pdf", "not really parsed here")
	testutil.Check(t, os.Mkdir(filepath.Join(root, "folder"), 0o700))
	writeFile(t, filepath.Join(root, "folder"), "child", "child\n")
	inner := testEnvironment(t, root)
	environment := &documentReader{inner: inner}
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"files":[{"path":"doc.pdf"},{"path":"folder"},{"path":"source.txt"}]}`)
	for _, want := range []string{"Document-Format: PDF", "Extracted-Range: 1-2", "Directory listing", "child", "source line"} {
		if !strings.Contains(output, want) {
			t.Fatalf("missing %q in %s", want, output)
		}
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"doc.pdf","old_text":"extracted","new_text":"changed"}`); err == nil {
		t.Fatal("document edit succeeded")
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"folder","old_text":"child","new_text":"changed"}`); err == nil {
		t.Fatal("directory edit succeeded")
	}
	mustCall(t, tools, environment, "edit", `{"path":"source.txt","old_text":"source line","new_text":"changed"}`)
	if got := readFile(t, root, "source.txt"); got != "changed\n" {
		t.Fatal(got)
	}
}

type cancelAfterFirst struct {
	inner  sandbox.Environment
	cancel context.CancelFunc
	reads  int
}

func (c *cancelAfterFirst) Isolation() sandbox.Isolation { return c.inner.Isolation() }
func (c *cancelAfterFirst) Workspace() string            { return c.inner.Workspace() }
func (c *cancelAfterFirst) CaptureDirectory() (string, string) {
	return c.inner.CaptureDirectory()
}
func (c *cancelAfterFirst) Quota() sandbox.QuotaReport { return c.inner.Quota() }
func (c *cancelAfterFirst) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return c.inner.CodeSession(runtime)
}
func (c *cancelAfterFirst) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	output, err := c.inner.Execute(ctx, operation)
	c.reads++
	if c.reads == 1 {
		c.cancel()
	}
	return output, err
}
func (c *cancelAfterFirst) Shutdown() error { return c.inner.Shutdown() }

type mutateAfterRead struct {
	inner sandbox.Environment
	root  string
}

func (m *mutateAfterRead) Isolation() sandbox.Isolation { return m.inner.Isolation() }
func (m *mutateAfterRead) Workspace() string            { return m.inner.Workspace() }
func (m *mutateAfterRead) CaptureDirectory() (string, string) {
	return m.inner.CaptureDirectory()
}
func (m *mutateAfterRead) Quota() sandbox.QuotaReport { return m.inner.Quota() }
func (m *mutateAfterRead) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return m.inner.CodeSession(runtime)
}
func (m *mutateAfterRead) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	output, err := m.inner.Execute(ctx, operation)
	if operation.Kind == sandbox.OpRead && operation.Path == "changing" {
		err = errors.Join(err, os.WriteFile(filepath.Join(m.root, "changing"), []byte("new value\n"), 0o600))
	}
	return output, err
}
func (m *mutateAfterRead) Shutdown() error { return m.inner.Shutdown() }

func TestBatchReadCancellationAndMutation(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "a", "alpha\n")
	writeFile(t, root, "b", "beta\n")
	writeFile(t, root, "changing", "old value\n")
	inner := testEnvironment(t, root)
	ctx, cancel := context.WithCancel(context.Background())
	cancelling := &cancelAfterFirst{inner: inner, cancel: cancel}
	composition := agent.Composition{Preset: agent.SourceSlim}
	tools := slimTools(t, composition, root)
	if _, err := tools[0].Execute(ctx, jsontext.Value(`{"files":[{"path":"a"},{"path":"b"}]}`), cancelling); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatalf("cancel error %v", err)
	}
	if _, err := call(t, tools, cancelling, "edit", `{"path":"a","edits":[{"oldText":"alpha","newText":"changed"}]}`); err == nil {
		t.Fatal("cancelled batch left receipt")
	}
	if readFile(t, root, "a") != "alpha\n" {
		t.Fatal("a changed")
	}
	regular := Builtins()
	mutating := &mutateAfterRead{inner: inner, root: root}
	output := mustCall(t, regular, mutating, "read", `{"files":[{"path":"changing"}]}`)
	if !strings.Contains(output, "old value") {
		t.Fatal(output)
	}
	if _, err := call(t, regular, mutating, "edit", `{"path":"changing","old_text":"old value","new_text":"bad"}`); err == nil {
		t.Fatal("mutated file authorized")
	}
	if readFile(t, root, "changing") != "new value\n" {
		t.Fatal("changing changed unexpectedly")
	}
}

func TestSlimToolsAcceptBatchReads(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "a", "alpha\nbeta\n")
	writeFile(t, root, "b", "gamma\n")
	environment := testEnvironment(t, root)
	composition := agent.Composition{Preset: agent.SourceSlim}
	tools := slimTools(t, composition, root)
	output := mustCall(t, tools, environment, "read", `{"files":[{"path":"a","offset":1,"limit":1},{"path":"b"}]}`)
	if !strings.Contains(output, "alpha") || !strings.Contains(output, "gamma") {
		t.Fatal(output)
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"a","edits":[{"oldText":"beta","newText":"bad"}]}`); err == nil {
		t.Fatal("hidden batch line authorized")
	}
	mustCall(t, tools, environment, "edit", `{"path":"a","edits":[{"oldText":"alpha","newText":"ALPHA"}]}`)
	if readFile(t, root, "a") != "ALPHA\nbeta\n" {
		t.Fatal(readFile(t, root, "a"))
	}
}
