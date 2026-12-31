package skills

import (
	"bytes"
	"io/fs"
	"os"
	"slices"
	"strings"
	"testing"
)

// The embedded set must equal the captured reference bundle inventory.
func TestEmbeddedFilesMatchReferenceBundle(t *testing.T) {
	source, err := os.ReadFile("testdata/bundle.txt")
	if err != nil {
		t.Fatal(err)
	}
	want := strings.Fields(string(source))
	if len(want) == 0 {
		t.Fatal("reference bundle inventory is empty")
	}
	var got []string
	if err := fs.WalkDir(Files, ".", func(path string, entry fs.DirEntry, err error) error {
		if err == nil && !entry.IsDir() {
			got = append(got, path)
		}
		return err
	}); err != nil {
		t.Fatal(err)
	}
	slices.Sort(want)
	slices.Sort(got)
	if !slices.Equal(got, slices.Compact(want)) {
		t.Fatalf("embedded %v\nreference %v", got, want)
	}
}

func TestEmbeddedBytesMatchSource(t *testing.T) {
	if err := fs.WalkDir(Files, ".", func(path string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() {
			return err
		}
		embedded, err := Files.ReadFile(path)
		if err != nil {
			return err
		}
		source, err := os.ReadFile(path)
		if err == nil && !bytes.Equal(embedded, source) {
			t.Errorf("%s differs from its source", path)
		}
		return err
	}); err != nil {
		t.Fatal(err)
	}
}
