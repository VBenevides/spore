package internal_test

import (
	"go/parser"
	"go/token"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// A build with CGO_ENABLED=0 silently skips a file that imports C.
// This test makes such a file a failure.
func TestNoFileImportsC(t *testing.T) {
	for _, root := range []string{"../cmd", "../internal", "../skills", "../docs"} {
		if err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
			if err != nil || entry.IsDir() || !strings.HasSuffix(path, ".go") {
				return err
			}
			source, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			file, err := parser.ParseFile(token.NewFileSet(), path, source, parser.ImportsOnly)
			if err != nil {
				return err
			}
			for _, spec := range file.Imports {
				if spec.Path.Value == `"C"` {
					t.Errorf("%s imports C", path)
				}
			}
			return nil
		}); err != nil {
			t.Fatal(err)
		}
	}
}
