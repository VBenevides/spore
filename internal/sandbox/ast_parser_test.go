package sandbox

import (
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestASTSearchPatternsAreReadOnlyBoundedAndConfined(t *testing.T) {
	if _, err := astExecutable(astExecutablePaths); err != nil {
		t.Skip(err)
	}
	for _, name := range []string{"none", "bubblewrap"} {
		t.Run(name, func(t *testing.T) {
			root, outside := t.TempDir(), t.TempDir()
			source := "fn main() { foo(1); foo(2); }\n"
			write := func(path, text string) {
				if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			write(filepath.Join(root, "example.rs"), source)
			write(filepath.Join(root, "sgconfig.yml"), "customLanguages:\n  rust:\n    libraryPath: ./untrusted.so\nruleDirs: [missing]\n")
			write(filepath.Join(outside, "secret.rs"), source)
			backend, err := SelectBackendWithWorker(name, os.Args[0])
			if err != nil {
				t.Fatal(err)
			}
			environment, err := backend.Create(context.Background(), Profile{Workspace: root})
			if err != nil {
				t.Skip(err)
			}
			t.Cleanup(func() {
				if err := environment.Shutdown(); err != nil {
					t.Error(err)
				}
			})
			search := func(path, pattern string) (Output, error) {
				return environment.Execute(context.Background(), Operation{Kind: OpASTSearch, Path: path, Pattern: pattern, Language: "rust", Limit: 1})
			}
			output, err := search(".", "foo($A)")
			if err != nil {
				t.Fatal(err)
			}
			var result map[string]any
			if err := json.Unmarshal([]byte(output.Stdout), &result); err != nil {
				t.Fatal(err)
			}
			matches, _ := result["matches"].([]any)
			if result["matching"] != "parser_ast" || result["range_base"] != float64(0) || len(matches) != 1 || !output.Truncated {
				t.Fatal(output.Stdout, output.Truncated)
			}
			if first := matches[0].(map[string]any); first["text"] != "foo(1)" || first["path"] != "example.rs" {
				t.Fatal(first)
			}
			if data, _ := os.ReadFile(filepath.Join(root, "example.rs")); string(data) != source {
				t.Fatal("the search changed the source")
			}
			if _, err := search(outside, "foo($A)"); err == nil {
				t.Fatal("searched outside the workspace")
			}
			if _, err := search(".", "foo("); err == nil {
				t.Fatal("a broken pattern passed")
			}
			if output, err = search(".", "absent()"); err != nil || !strings.Contains(output.Stdout, `"matches":[]`) {
				t.Fatal(output.Stdout, err)
			}
			write(filepath.Join(root, "broken.rs"), "fn main() { @@@ }\n")
			if _, err := search(".", "foo($A)"); err == nil || !strings.Contains(err.Error(), "parser ERROR nodes") {
				t.Fatal(err)
			}
		})
	}
}
