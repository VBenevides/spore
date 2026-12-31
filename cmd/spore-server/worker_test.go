package main

import (
	"context"
	"os"
	"os/exec"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// A release holds no spore-worker, so the server must serve the sandbox itself.
func TestServerIsItsOwnSandboxWorker(t *testing.T) {
	if _, err := exec.LookPath("bwrap"); err != nil {
		t.Skip(err)
	}
	c := newCLI(t)
	write(t, c.workspace+"/a.txt", "worker fixture")
	backend, err := sandbox.SelectBackendWithWorker("bubblewrap", os.Args[0])
	if err != nil {
		t.Fatal(err)
	}
	environment, err := backend.Create(context.Background(), sandbox.Profile{
		Workspace: c.workspace, Scratch: t.TempDir(),
	})
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, environment.Shutdown)
	output, err := environment.Execute(context.Background(), sandbox.Operation{Kind: sandbox.OpRead, Path: "a.txt", Offset: 1, Limit: 5})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(output.Stdout, "worker fixture") {
		t.Fatal(output.Stdout, output.Stderr)
	}
}
