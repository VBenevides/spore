package tools

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/sandbox"
)

func TestEditTakesASandboxPath(t *testing.T) {
	if _, err := exec.LookPath("bwrap"); err != nil {
		t.Skip(err)
	}
	root := t.TempDir()
	environment := documentBox(t, sandbox.NewBubblewrapBackend(os.Args[0]), sandbox.Profile{Workspace: root})
	tools := Builtins()
	for _, step := range [][2]string{
		{"write", `{"path":"/workspace/r.md","content":"one\ntwo\n"}`},
		{"edit", `{"path":"/workspace/r.md","edits":[{"oldText":"two","newText":"three"}]}`},
		{"read", `{"path":"/workspace/r.md"}`},
		{"edit", `{"files":[{"path":"/workspace/r.md","edits":[{"oldText":"one","newText":"1"}]}]}`},
	} {
		for _, tool := range tools {
			if tool.Definition().Name != step[0] {
				continue
			}
			if _, err := tool.Execute(context.Background(), jsontext.Value(step[1]), environment); err != nil {
				t.Fatal(step, err)
			}
		}
	}
	if data, err := os.ReadFile(filepath.Join(root, "r.md")); err != nil || string(data) != "1\nthree\n" {
		t.Fatalf("%q %v", data, err)
	}
}
