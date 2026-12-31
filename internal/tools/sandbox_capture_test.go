//go:build unix

package tools

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// The test program is also the worker of the sandbox.
func TestMain(m *testing.M) {
	if len(os.Args) > 1 && os.Args[1] == "--execution-worker" {
		if err := sandbox.WorkerMain(); err != nil {
			fmt.Fprint(os.Stderr, err)
			os.Exit(1)
		}
		os.Exit(0)
	}
	if len(os.Args) > 1 && os.Args[1] == "--document-worker" {
		os.Exit(documents.Main(os.Args[1:]))
	}
	os.Exit(m.Run())
}

func TestSandboxToolCaptureUsesThePrivateOutput(t *testing.T) {
	if _, err := exec.LookPath("bwrap"); err != nil {
		t.Skip(err)
	}
	workspace := t.TempDir()
	start := func() sandbox.Environment {
		environment, err := sandbox.NewBubblewrapBackend(os.Args[0]).Create(context.Background(), sandbox.Profile{Workspace: workspace})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { testutil.Check(t, environment.Shutdown()) })
		return environment
	}
	environment, tools := start(), Builtins()
	text := mustCall(t, tools, environment, "bash", `{"command":"seq 1 1000"}`)
	reference := captureReferenceFromOutput(t, text)
	host, visible := environment.CaptureDirectory()
	if !strings.HasPrefix(reference, "/output/spore-reduced-") || strings.Contains(text, host) {
		t.Fatal(reference, text)
	}
	kept := host + strings.TrimPrefix(reference, visible)
	for path, mode := range map[string]os.FileMode{kept: 0o600, filepath.Dir(kept): 0o700} {
		if info, err := os.Stat(path); err != nil || info.Mode().Perm() != mode {
			t.Fatal(path, info, err)
		}
	}
	path := `{"path":` + jsonString(reference)
	if recovered := mustCall(t, tools, environment, "read", path+`}`); !strings.Contains(recovered, "1000") {
		t.Fatal(recovered)
	}
	if _, err := call(t, tools, environment, "write", path+`,"content":"overwrite"}`); err == nil || !strings.Contains(err.Error(), "private output captures") {
		t.Fatal(err)
	}
	if output, err := call(t, tools, start(), "read", path+`}`); err == nil {
		t.Fatal("another environment read the capture", output)
	}
	testutil.Check(t, environment.Shutdown())
	if _, err := os.Stat(host); err == nil {
		t.Fatal("the capture stays after shutdown")
	}
}
