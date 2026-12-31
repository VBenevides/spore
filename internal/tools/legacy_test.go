package tools

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestDocumentReadsNeverAuthorizeEdits(t *testing.T) {
	for _, format := range []string{"PDF", "DOCX", "XLS", "XLSX", "XLSM", "XLSB", "XLA", "XLAM", "ODS"} {
		root := t.TempDir()
		writeFile(t, root, "file", "original text")
		inner := testEnvironment(t, root)
		environment := &documentFormatEnv{inner: inner, format: format}
		tools := Builtins()
		read := tools[0]
		edit := tools[2]
		write := tools[1]
		readArgs := []byte(`{"path":"file"}`)
		if _, err := read.Execute(context.Background(), readArgs, environment); err != nil {
			t.Fatal(err)
		}
		environment.document = true
		if _, err := read.Execute(context.Background(), readArgs, environment); err != nil {
			t.Fatal(err)
		}
		_, err := edit.Execute(context.Background(), []byte(`{"path":"file","old_text":"original","new_text":"changed"}`), environment)
		if err == nil || !strings.Contains(err.Error(), "extracted documents do not authorize") {
			t.Fatalf("%s: %v", format, err)
		}
		if environment.edits != 0 {
			t.Fatalf("%s sent edit", format)
		}
		if readFile(t, root, "file") != "original text" {
			t.Fatalf("%s changed file", format)
		}
		if _, err := write.Execute(context.Background(), []byte(`{"path":"file","content":"explicit replacement"}`), environment); err != nil {
			t.Fatal(err)
		}
		if readFile(t, root, "file") != "explicit replacement" {
			t.Fatalf("%s write failed", format)
		}
	}
}

type documentFormatEnv struct {
	inner    sandbox.Environment
	document bool
	format   string
	edits    int
}

func (d *documentFormatEnv) Isolation() sandbox.Isolation { return d.inner.Isolation() }
func (d *documentFormatEnv) Workspace() string            { return d.inner.Workspace() }
func (d *documentFormatEnv) CaptureDirectory() (string, string) {
	return d.inner.CaptureDirectory()
}
func (d *documentFormatEnv) Quota() sandbox.QuotaReport { return d.inner.Quota() }
func (d *documentFormatEnv) CodeSession(runtime sandbox.Runtime) (sandbox.CodeSession, error) {
	return d.inner.CodeSession(runtime)
}
func (d *documentFormatEnv) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind == sandbox.OpRead && d.document {
		return sandbox.Output{Stdout: "Document-Format: " + d.format + "\nSource-SHA256: " +
			strings.Repeat("a", 64) + "\nExtracted-Range: 1-3\nVersion: " + strings.Repeat("b", 64) +
			"\nRead-Range: 1-2000\n1: fake\n"}, nil
	}
	if operation.Kind == sandbox.OpVerifiedEdit || operation.Kind == sandbox.OpVerifiedEditBatch {
		d.edits++
	}
	return d.inner.Execute(ctx, operation)
}
func (d *documentFormatEnv) Shutdown() error { return d.inner.Shutdown() }

func TestEmptyFileReceiptAndEdits(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "empty", "")
	environment := testEnvironment(t, root)
	tools := Builtins()
	output := mustCall(t, tools, environment, "read", `{"path":"empty"}`)
	if !strings.Contains(output, "Version: ") || !strings.Contains(output, "Read-Range: 1-0") {
		t.Fatal(output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"empty","old_text":"","new_text":"first\nsecond\n"}`)
	if readFile(t, root, "empty") != "first\nsecond\n" {
		t.Fatal("empty insert failed")
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"empty","old_text":"","new_text":"again\n"}`); err == nil || !strings.Contains(err.Error(), "empty old_text requires an empty file") {
		t.Fatalf("nonempty empty old_text: %v", err)
	}
	if readFile(t, root, "empty") != "first\nsecond\n" {
		t.Fatal("failed empty edit changed file")
	}

	writeFile(t, root, "file", "existing\n")
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if _, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"inserted\n"}`); err == nil || !strings.Contains(err.Error(), "empty old_text requires an empty file") {
		t.Fatalf("empty old text on nonempty: %v", err)
	}
	// Failed empty old_text keeps the receipt for a corrected retry.
	mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"existing","new_text":"replaced"}`)
	if readFile(t, root, "file") != "replaced\n" {
		t.Fatal("corrected edit failed")
	}

	writeFile(t, root, "stale", "")
	mustCall(t, tools, environment, "read", `{"path":"stale"}`)
	writeFile(t, root, "stale", "external\n")
	if _, err := call(t, tools, environment, "edit", `{"path":"stale","old_text":"","new_text":"inserted\n"}`); err == nil || !strings.Contains(err.Error(), "file version changed") {
		t.Fatalf("stale empty edit: %v", err)
	}
	if readFile(t, root, "stale") != "external\n" {
		t.Fatal("stale empty edit changed file")
	}

	target := filepath.Join(root, "target")
	testutil.Check(t, os.WriteFile(target, nil, 0o600))
	alias := filepath.Join(root, "alias")
	testutil.Check(t, os.Symlink("target", alias))
	mustCall(t, tools, environment, "read", `{"path":"alias"}`)
	if _, err := call(t, tools, environment, "edit", `{"path":"alias","old_text":"","new_text":"inserted\n"}`); err == nil || !strings.Contains(err.Error(), "symlink") {
		t.Fatalf("symlink empty edit: %v", err)
	}
	if data, _ := os.ReadFile(target); len(data) != 0 {
		t.Fatal("symlink target changed")
	}
	if link, err := os.Lstat(alias); err != nil || link.Mode()&os.ModeSymlink == 0 {
		t.Fatal("symlink replaced")
	}

	readonly := filepath.Join(root, "read-only")
	testutil.Check(t, os.WriteFile(readonly, nil, 0o444))
	mustCall(t, tools, environment, "read", `{"path":"read-only"}`)
	if _, err := call(t, tools, environment, "edit", `{"path":"read-only","old_text":"","new_text":"inserted\n"}`); err == nil {
		t.Fatal("read-only edit succeeded")
	}
	if info, _ := os.Stat(readonly); info.Mode().Perm() != 0o444 {
		t.Fatalf("mode changed %o", info.Mode().Perm())
	}
	testutil.Check(t, os.Chmod(readonly, 0o644))

	writeFile(t, root, "empty2", "")
	mustCall(t, tools, environment, "write", `{"path":"empty2","content":""}`)
	if data, _ := os.ReadFile(filepath.Join(root, "empty2")); len(data) != 0 {
		t.Fatal("write empty failed")
	}
	writeFile(t, root, "content", "content\n")
	mustCall(t, tools, environment, "write", `{"path":"content","content":""}`)
	if data, _ := os.ReadFile(filepath.Join(root, "content")); len(data) != 0 {
		t.Fatal("write empty truncate failed")
	}
	writeFile(t, root, "empty3", "")
	mustCall(t, tools, environment, "write", `{"path":"empty3","content":"replacement\n"}`)
	if readFile(t, root, "empty3") != "replacement\n" {
		t.Fatal("write nonempty failed")
	}
}
