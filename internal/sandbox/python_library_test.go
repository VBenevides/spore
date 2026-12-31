package sandbox

import (
	"os"
	"path/filepath"
	"testing"
)

// E5: one discovery gives the same answer for a prefix each time.
func TestPythonLibraryCheckIsReused(t *testing.T) {
	with, without := t.TempDir(), t.TempDir()
	library := filepath.Join(with, "lib", "python3.14")
	if err := os.MkdirAll(library, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(library, "os.py"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	libraries := map[string]bool{}
	for range 2 {
		if !hasPythonLibrary(with, libraries) || hasPythonLibrary(without, libraries) {
			t.Fatal(libraries)
		}
	}
	if len(libraries) != 2 {
		t.Fatal(libraries)
	}
}
