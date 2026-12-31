package policy

import "testing"

// A check can run while the parser loads, and it reads the same commands.
func TestShellParserLoadsBesideACheck(t *testing.T) {
	WarmShellParser()
	WarmShellParser()
	tree, ok := parseShell("ls -la | wc -l")
	if !ok || !tree.complete || tree.root.HasError() {
		t.Fatal(ok)
	}
	loadShellParser()
}
