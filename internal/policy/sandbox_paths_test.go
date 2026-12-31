package policy

import (
	"os"
	"path/filepath"
	"testing"
)

func TestSandboxPathsAreJudgedAsHostFolders(t *testing.T) {
	workspace, reference := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(workspace, "a.png"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	p := DefaultGuardPolicy()
	p.Workspace, p.ReadOnlyRoots = workspace, []string{reference}
	p.DenyPaths.DenyRead = append(p.DenyPaths.DenyRead, filepath.Join(workspace, "private.txt"))
	g, err := NewGuard(p)
	if err != nil {
		t.Fatal(err)
	}
	g.SetSandboxPaths([]SandboxPath{{"/workspace", workspace}, {"/references/0", reference}, {Inside: "/output"}})
	read := func(path string) GuardAction { return g.CheckFileTool("read", map[string]any{"path": path}).Action }
	write := func(path string) GuardAction {
		return g.CheckFileTool("write", map[string]any{"path": path, "content": "x"}).Action
	}
	for _, mode := range []ApprovalMode{ApprovalOff, ApprovalLax, ApprovalStrict} {
		g.SetApprovalPolicy(mode)
		for _, path := range []string{"/workspace/a.png", "/references/0/b", "/output/capture"} {
			if got := read(path); got != GuardAllow {
				t.Error(mode, "read", path, got)
			}
		}
		if got := write("/workspace/new.md"); got != GuardAllow {
			t.Error(mode, "write", got)
		}
		if got := g.CheckCommand("ls -lh /workspace/a.png").Action; got != GuardAllow {
			t.Error(mode, "ls", got)
		}
		// A deny rule holds for both spellings.
		for _, path := range []string{"private.txt", "/workspace/private.txt"} {
			if got := read(path); got != GuardDeny {
				t.Error(mode, "denied read", path, got)
			}
		}
		// The sandbox name gets the same answer as the relative path.
		for _, name := range []string{".git/config", ".spore/config.toml", ".env"} {
			if read("/workspace/"+name) != read(name) || write("/workspace/"+name) != write(name) {
				t.Error(mode, "differs", name)
			}
		}
	}
	// A path that leaves the folder is still outside it.
	g.SetApprovalPolicy(ApprovalLax)
	for _, path := range []string{"/workspace/../etc/passwd", "/workspacex/a", "/references/1/b"} {
		if got := read(path); got == GuardAllow {
			t.Error("allowed", path)
		}
	}
	if got := write("/output/x"); got == GuardAllow {
		t.Error("write to captures", got)
	}
}
