//go:build unix

package tools

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func TestAutomaticExactEditKeepsOtherLines(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\ndelta\n")
	mustCall(t, Builtins(), testEnvironment(t, root), "edit", `{"path":"file","old_text":"beta","new_text":"BETA"}`)
	assertEditContents(t, root, "alpha\nBETA\ngamma\ndelta\n")
}

func TestUnreadFileRequiresReceiptOnlyForSlim(t *testing.T) {
	for _, slim := range []bool{false, true} {
		root := t.TempDir()
		writeFile(t, root, "file", "one\n")
		tools := Builtins()
		if slim {
			tools = slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		}
		_, err := call(t, tools, testEnvironment(t, root), "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)
		if (err != nil) != slim {
			t.Fatal(slim, err)
		}
		want := "ONE\n"
		if slim {
			want = "one\n"
		}
		assertEditContents(t, root, want)
	}
}

func TestEmptyFileReceiptLifecycle(t *testing.T) {
	t.Run("fill and refuse another insertion", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "file", "")
		environment := testEnvironment(t, root)
		tools := Builtins()
		read := mustCall(t, tools, environment, "read", `{"path":"file"}`)
		if !strings.Contains(read, "Version: ") || !strings.Contains(read, "Read-Range: 1-0") {
			t.Fatal(read)
		}
		mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"first\nsecond\n"}`)
		assertEditContents(t, root, "first\nsecond\n")
		_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"again\n"}`)
		if err == nil || !strings.Contains(err.Error(), "empty old_text requires an empty file") {
			t.Fatal(err)
		}
		assertEditContents(t, root, "first\nsecond\n")
	})
	t.Run("nonempty retry", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "file", "existing\n")
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"inserted\n"}`)
		if err == nil || !strings.Contains(err.Error(), "empty old_text requires an empty file") {
			t.Fatal(err)
		}
		assertEditContents(t, root, "existing\n")
		mustCall(t, tools, environment, "edit", `{"path":"file","old_text":"existing","new_text":"replaced"}`)
		assertEditContents(t, root, "replaced\n")
	})
	t.Run("stale receipt", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "file", "")
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		writeFile(t, root, "file", "external\n")
		_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"inserted\n"}`)
		if err == nil || !strings.Contains(err.Error(), "file version changed") {
			t.Fatal(err)
		}
		assertEditContents(t, root, "external\n")
	})
	t.Run("symlink alias", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "target", "")
		if err := os.Symlink("target", filepath.Join(root, "file")); err != nil {
			t.Fatal(err)
		}
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		_, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"inserted\n"}`)
		if err == nil || !strings.Contains(err.Error(), "symlink") {
			t.Fatal(err)
		}
		if readFile(t, root, "target") != "" {
			t.Fatal("symlink target changed")
		}
		info, err := os.Lstat(filepath.Join(root, "file"))
		if err != nil || info.Mode()&os.ModeSymlink == 0 {
			t.Fatal("symlink changed", err)
		}
	})
	t.Run("read only", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "file", "")
		path := filepath.Join(root, "file")
		if err := os.Chmod(path, 0o444); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = os.Chmod(path, 0o644) })
		environment := testEnvironment(t, root)
		tools := Builtins()
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		if _, err := call(t, tools, environment, "edit", `{"path":"file","old_text":"","new_text":"inserted\n"}`); err == nil {
			t.Fatal("read-only file was edited")
		}
		assertEditContents(t, root, "")
		info, err := os.Stat(path)
		if err != nil || info.Mode().Perm() != 0o444 {
			t.Fatal("file permissions changed", err)
		}
	})
}

func TestWritesOfEmptyAndNonemptyContent(t *testing.T) {
	for _, c := range []struct{ before, after string }{{"", ""}, {"content\n", ""}, {"", "replacement\n"}} {
		root := t.TempDir()
		writeFile(t, root, "file", c.before)
		mustCall(t, Builtins(), testEnvironment(t, root), "write", fmt.Sprintf(`{"path":"file","content":%q}`, c.after))
		assertEditContents(t, root, c.after)
	}
}
