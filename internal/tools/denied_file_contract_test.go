//go:build unix

package tools

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestAllFileToolsRefuseDeniedPaths(t *testing.T) {
	workspace, home := t.TempDir(), t.TempDir()
	ssh := filepath.Join(home, ".ssh")
	if err := os.Mkdir(ssh, 0o700); err != nil {
		t.Fatal(err)
	}
	writeFile(t, ssh, "id_rsa", "PRIVATE-KEY-CONTENT")
	key := filepath.Join(ssh, "id_rsa")
	backend := &sandbox.DirectBackend{Worker: os.Args[0]}
	denied := policy.DefaultDenyPaths()
	environment, err := backend.Create(t.Context(), sandbox.Profile{
		Workspace: workspace, Scratch: t.TempDir(), HostPaths: true, DenyPaths: &denied, DenyHome: home,
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = environment.Shutdown() })
	tools := Builtins()
	for _, c := range []struct{ name, args string }{
		{"read", fmt.Sprintf(`{"path":%q,"offset":1,"limit":10}`, key)},
		{"write", fmt.Sprintf(`{"path":%q,"content":"x"}`, key)},
		{"edit", fmt.Sprintf(`{"path":%q,"old_text":"PRIVATE","new_text":"x"}`, key)},
		{"search", fmt.Sprintf(`{"path":%q,"query":"PRIVATE"}`, ssh)},
		{"ast_search", fmt.Sprintf(`{"path":%q,"pattern":"x","language":"rust"}`, ssh)},
	} {
		_, err := call(t, tools, environment, c.name, c.args)
		var denied *sandbox.Error
		if !errors.As(err, &denied) || denied.Kind != sandbox.KindDenied || !strings.Contains(denied.Message, "denied") {
			t.Errorf("%s did not return a denial: %v", c.name, err)
		}
		if err != nil && strings.Contains(err.Error(), "PRIVATE-KEY-CONTENT") {
			t.Errorf("%s disclosed denied content", c.name)
		}
		if got := readFile(t, ssh, "id_rsa"); got != "PRIVATE-KEY-CONTENT" {
			t.Fatal("denied path changed", c.name)
		}
	}
	// Use the same tool set so a denied read cannot leave an edit receipt.
	if _, err := call(t, tools, environment, "read", fmt.Sprintf(`{"path":%q,"offset":1,"limit":10}`, key)); err == nil {
		t.Fatal("denied read succeeded")
	}
	_, err = call(t, tools, environment, "edit", fmt.Sprintf(`{"path":%q,"old_text":"PRIVATE","new_text":"x"}`, key))
	if err == nil || !strings.Contains(err.Error(), "denied") {
		t.Fatal("denied read authorized an edit", err)
	}
	if got := readFile(t, ssh, "id_rsa"); got != "PRIVATE-KEY-CONTENT" {
		t.Fatal("denied retry changed file")
	}
	writeFile(t, workspace, "note.txt", "alpha beta\n")
	read := mustCall(t, tools, environment, "read", `{"path":"note.txt","offset":1,"limit":10}`)
	if !strings.Contains(read, "alpha beta") {
		t.Fatal(read)
	}
	edit := mustCall(t, tools, environment, "edit", `{"path":"note.txt","old_text":"alpha","new_text":"gamma"}`)
	if !strings.Contains(edit, "file edited") || readFile(t, workspace, "note.txt") != "gamma beta\n" {
		t.Fatal(edit)
	}
}

func TestShellBatchReceiptUsesReturnedVersion(t *testing.T) {
	const changed = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{
		Stdout: fmt.Sprintf(`[{"version":%q,"start":1,"end":2}]`, changed),
	}}}
	reads, ok := simpleShellReads("cat file")
	if !ok {
		t.Fatal("cat was not recognized")
	}
	box := &receiptsBox{book: newReceiptBook()}
	notes := recordShellReadReceipts(context.Background(), environment, box, reads)
	if len(notes) != 1 || !strings.Contains(notes[0], "Read-Range: 1-2") {
		t.Fatal(notes)
	}
	ranges := box.book.Receipts[receiptKey(environment, "file")]
	if len(ranges) != 1 || ranges[0] != (receipt{changed, 1, 2}) {
		t.Fatal(ranges)
	}
}
