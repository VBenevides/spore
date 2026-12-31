package sandbox

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

// A scan on several processors gives the masks of a walk in directory order and
// keeps the entry limit.
func TestScanKeepsWalkOrderAndLimit(t *testing.T) {
	root := t.TempDir()
	entries := 0
	for i := range 40 {
		for j := range 10 {
			directory := filepath.Join(root, fmt.Sprintf("d%02d", i), fmt.Sprintf("s%d", j))
			if err := os.MkdirAll(directory, 0o700); err != nil {
				t.Fatal(err)
			}
			write(t, filepath.Join(directory, ".env"), "x", 0o600)
			write(t, filepath.Join(directory, "plain"), "x", 0o600)
		}
	}
	names := denyNamePatterns(policy.DefaultDenyPaths())
	var want []deniedMask
	var walk func(string, string)
	walk = func(directory, target string) {
		file, err := os.Open(directory)
		if err != nil {
			t.Fatal(err)
		}
		list, err := file.ReadDir(-1)
		testutil.Close(t, file)
		if err != nil {
			t.Fatal(err)
		}
		entries += len(list)
		for _, entry := range list {
			switch name := entry.Name(); {
			case protectedName(name) || names.match(name):
				want = append(want, deniedMask{join(target, name), entry.IsDir()})
			case entry.IsDir():
				walk(join(directory, name), join(target, name))
			}
		}
	}
	walk(root, "/workspace")
	if len(want) != 400 {
		t.Fatal("fixture masks", len(want))
	}
	for range 5 {
		s := scanner{names: names, limit: entries}
		if err := s.scan(root, "/workspace"); err != nil || !slices.Equal(s.masks, want) || s.count != entries {
			t.Fatal(err, len(s.masks), s.count, entries)
		}
		s = scanner{names: names, limit: entries - 1}
		if err := s.scan(root, "/workspace"); err == nil || !strings.Contains(err.Error(), "secret-path scan exceeds") || s.masks != nil {
			t.Fatal(err, len(s.masks))
		}
	}
}
