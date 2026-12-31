package internal_test

import (
	"os/exec"
	"strings"
	"testing"
)

// The terminal client must not link server, tool, or credential packages.
func TestTUIImportBoundary(t *testing.T) {
	out, err := exec.Command("go", "list", "-deps", "../cmd/spore-tui", "./tui").Output()
	if err != nil {
		t.Fatal(err)
	}
	const prefix = "github.com/VBenevides/spore/internal/"
	for _, dependency := range strings.Fields(string(out)) {
		name, ok := strings.CutPrefix(dependency, prefix)
		if ok && name != "tui" && name != "protocol" {
			t.Errorf("the TUI imports %s", name)
		}
	}
}
