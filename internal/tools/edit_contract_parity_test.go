package tools

import (
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func assertEditContents(t *testing.T, root, want string) {
	t.Helper()
	if got := readFile(t, root, "file"); got != want {
		t.Fatalf("file changed unexpectedly: %.100q, want %.100q", got, want)
	}
}

func TestEditMetadataDescribesReceiptLifecycle(t *testing.T) {
	edit := Builtins()[2]
	description := edit.Definition().Description
	for _, want := range []string{
		"Attempts consume read ranges",
		"exact version, unique matches, no overlaps",
		"Displayed changed lines authorize follow-up edits",
		"Batch preflight precedes ordered, not atomic, writes",
		"Read complete matches first",
	} {
		if !strings.Contains(description, want) {
			t.Errorf("missing %q in %s", want, description)
		}
	}
	for _, dropped := range []string{"Carried-Range rebases", "Reread affected paths"} {
		if strings.Contains(description, dropped) {
			t.Error("description includes error-only guidance", dropped)
		}
	}
	snippet := edit.(agent.Snippeter).PromptSnippet()
	for _, want := range []string{
		"files[] for a preflighted batch", "Inspect changed lines", "reread omitted/stale ranges", "Read-Range: 1-0",
	} {
		if !strings.Contains(snippet, want) {
			t.Errorf("missing %q in %s", want, snippet)
		}
	}
}

func TestMultipleHunksApplyAsOneEdit(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "alpha\nbeta\ngamma\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	read := mustCall(t, tools, environment, "read", `{"path":"file"}`)
	if !strings.Contains(read, "Read-Range: 1-3") {
		t.Fatal(read)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"old_text":"alpha","new_text":"ALPHA"},{"old_text":"gamma","new_text":"GAMMA"}]}`)
	assertEditContents(t, root, "ALPHA\nbeta\nGAMMA\n")
}

func TestTruncatedAutomaticReadNamesNextCall(t *testing.T) {
	var content strings.Builder
	for line := 1; line <= 2200; line++ {
		fmt.Fprintf(&content, "line %04d padding padding padding\n", line)
	}
	root := t.TempDir()
	writeFile(t, root, "file", content.String())
	environment := testEnvironment(t, root)
	_, err := call(t, Builtins(), environment, "edit", `{"path":"file","old_text":"line 2100 padding","new_text":"changed"}`)
	if err == nil {
		t.Fatal("truncated read authorized edit")
	}
	for _, want := range []string{
		"automatic read was truncated", "Read-Range: 1-", "offset", "limit 2000", "truncated automatic read cannot authorize an edit",
	} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
	assertEditContents(t, root, content.String())
}
