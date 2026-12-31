package harness

import (
	"path/filepath"
	"testing"
)

func TestListedPagesSkipWithdrawnPrompts(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Withdrawn.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, record := range []string{
		`{"type":"session","page_context_version":1}`,
		`{"type":"message","message":{"role":"user","text":"failed"}}`,
		`{"type":"prompt_withdrawn","prompt_id":2}`,
		`{"type":"message","message":{"role":"user","text":"again"}}`,
	} {
		if err := session.Append([]byte(record)); err != nil {
			t.Fatal(err)
		}
	}
	want := session.PageCount()
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if got, _, err := sessionPageCount(path); err != nil || got != want || got != len("a") {
		t.Fatal(got, want, err)
	}
}
