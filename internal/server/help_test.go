package server

import (
	"os"
	"strings"
	"testing"
)

func TestHelpMatchesSharedLayout(t *testing.T) {
	data, err := os.ReadFile("../../docs/state-layout.txt")
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"--read-only-host", "locked PLAN with no EXEC", string(data), "~/.spore/system_prompt.md"} {
		if !strings.Contains(helpText, want) {
			t.Fatalf("help missing %q", want[:min(len(want), 80)])
		}
	}
}
