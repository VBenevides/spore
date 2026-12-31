package protocol

import (
	"strings"
	"testing"
)

func TestGrowingText(t *testing.T) {
	var growing GrowingText
	var text, want string
	var earlier []string
	for range 500 {
		text, want = growing.Append(text, "界 "), want+"界 "
		earlier = append(earlier, text)
	}
	if text != want {
		t.Fatal("appended text differs")
	}
	for i, value := range earlier {
		if value != strings.Repeat("界 ", i+1) {
			t.Fatal("an earlier result changed", i)
		}
	}
	// A shorter or replaced text starts again and leaves old results alone.
	for _, current := range []string{want[:len(want)/2], "other", ""} {
		if got := growing.Append(current, "!"); got != current+"!" || text != want {
			t.Fatal("replaced text", current, got)
		}
	}
}
