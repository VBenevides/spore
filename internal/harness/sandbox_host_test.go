//go:build sandbox

// Tests that need real host tools. Run them with:
// SPORE_GO_WORKER=$PWD/build/go/spore-worker go test -tags sandbox ./internal/harness
package harness

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

func realPool(t *testing.T) (*delegationFixture, *DelegationPool) {
	t.Helper()
	worker := os.Getenv("SPORE_GO_WORKER")
	if worker == "" {
		t.Fatal("set SPORE_GO_WORKER to the built spore-worker binary")
	}
	f := newDelegationFixture(t, 1, policy.ModeExec)
	backend, err := sandbox.SelectBackendWithWorker("bubblewrap", worker)
	if err != nil {
		t.Fatal(err)
	}
	pool, err := NewDelegationPool(f.config, backend, f.model, "bubblewrap-smoke")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { pool.Shutdown() })
	return f, pool
}

func TestBubblewrapSubagentWritesOnlyItsCopyBeforeApply(t *testing.T) {
	f, pool := realPool(t)
	child, err := pool.SpawnIsolated(context.Background(), "write smoke.txt")
	if err != nil {
		t.Fatal(err)
	}
	if event := terminalEvents(t, pool, 1)[0]; event.Status != "completed" {
		t.Fatalf("%#v", event)
	}
	path := filepath.Join(f.workspace, "smoke.txt")
	if _, err := os.Stat(path); err == nil {
		t.Fatal("the child wrote the parent workspace")
	}
	if _, err := pool.Inspect(child); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Apply(child); err != nil {
		t.Fatal(err)
	}
	if data, err := os.ReadFile(path); err != nil || string(data) != "child output" {
		t.Fatal(string(data), err)
	}
}

func TestBubblewrapSharedSubagentEditsTheParent(t *testing.T) {
	f, pool := realPool(t)
	child, err := pool.Spawn(context.Background(), "write shared-smoke.txt")
	if err != nil {
		t.Fatal(err)
	}
	event := terminalEvents(t, pool, 1)[0]
	if event.Status != "completed" || event.Isolated {
		t.Fatalf("%#v", event)
	}
	path := filepath.Join(f.workspace, "shared-smoke.txt")
	if data, err := os.ReadFile(path); err != nil || string(data) != "child output" {
		t.Fatal(string(data), err)
	}
	if _, err := pool.Apply(child); err == nil {
		t.Fatal("applied a shared child")
	}
	if err := pool.Discard(child); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatal("discard removed the parent file")
	}
}

func TestDefaultPDFTemplateCompiles(t *testing.T) {
	template, err := os.ReadFile("../../skills/generate-pdf/references/default_template.typ")
	if err != nil {
		t.Fatal(err)
	}
	root := t.TempDir()
	source, pdf := filepath.Join(root, "report.typ"), filepath.Join(root, "report.pdf")
	if err := os.WriteFile(source, template, 0o600); err != nil {
		t.Fatal(err)
	}
	command := exec.Command("typst", "compile", "--root", root, source, pdf)
	command.Env = append(os.Environ(), "TYPST_PACKAGE_CACHE_PATH="+filepath.Join(root, "packages"))
	if output, err := command.CombinedOutput(); err != nil {
		t.Fatal(err, string(output))
	}
	data, err := os.ReadFile(pdf)
	if err != nil || len(data) <= 1000 || !strings.HasPrefix(string(data), "%PDF-") {
		t.Fatal(len(data), err)
	}
}
