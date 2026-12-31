package docs

import (
	"os"
	"testing"
)

func TestStateLayoutMatchesSource(t *testing.T) {
	source, err := os.ReadFile("state-layout.txt")
	if err != nil || StateLayout == "" || StateLayout != string(source) {
		t.Fatalf("embedded state layout differs: %v", err)
	}
}
