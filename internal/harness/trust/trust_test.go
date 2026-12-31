package trust

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestTrust(t *testing.T) {
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	approve := func(text string) []Approval {
		if err := os.WriteFile(root+"/c.json", []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
		sum := sha256.Sum256([]byte(text))
		return []Approval{{ProjectRoot: root, Configuration: "c.json", SHA256: hex.EncodeToString(sum[:])}}
	}
	good := `{"lsp":{"go":{"program":"/bin/gopls","arguments":["serve"]}}}`
	approvals := approve(good)
	got, err := Command(root, "c.json", approvals, "lsp", "go")
	if err != nil || got.Program() != "/bin/gopls" || got.Arguments()[0] != "serve" || got.ProjectRoot() != root ||
		got.ConfigurationSHA256() != approvals[0].SHA256 {
		t.Fatal(got, err)
	}
	denied := func(name string, project, config string, a []Approval, family, command string) {
		t.Helper()
		if _, err := Command(project, config, a, family, command); err == nil {
			t.Error("accepted", name)
		} else if !errors.Is(err, fs.ErrPermission) && !strings.HasPrefix(err.Error(), "invalid approved") {
			t.Error(name, err)
		}
	}
	denied("no approval", root, "c.json", nil, "lsp", "go")
	denied("duplicate", root, "c.json", append(approvals, approvals...), "lsp", "go")
	denied("family", root, "c.json", approvals, "shell", "go")
	denied("absent", root, "c.json", approvals, "mcp", "go")
	denied("parent", root, "../c.json", approvals, "lsp", "go")
	for name, text := range map[string]string{
		"unknown":  `{"other":{}}`,
		"extra":    `{"lsp":{"go":{"program":"/x","env":{}}}}`,
		"relative": `{"lsp":{"go":{"program":"gopls"}}}`,
		"dots":     `{"lsp":{"go":{"program":"/a/../x"}}}`,
		"large":    `{"lsp":{"go":{"program":"/x","arguments":["` + strings.Repeat("a", 4097) + `"]}}}`,
		"size":     strings.Repeat(" ", configLimit+1),
	} {
		denied(name, root, "c.json", approve(text), "lsp", "go")
	}
	approve(good + " ")
	denied("changed", root, "c.json", approvals, "lsp", "go")
	current := approve(good)
	if err := os.Rename(root+"/c.json", root+"/real"); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("real", root+"/c.json"); err != nil {
		t.Fatal(err)
	}
	denied("symlink", root, "c.json", current, "lsp", "go")
}
