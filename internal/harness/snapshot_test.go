package harness

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestSnapshotIgnoresFailClosedAtMemoryBounds(t *testing.T) {
	for _, kind := range []string{"bytes", "rules", "directory entries"} {
		t.Run(kind, func(t *testing.T) {
			config := promptFixture(t)
			switch kind {
			case "bytes":
				if err := os.WriteFile(filepath.Join(config.Workspace, ".gitignore"), []byte(strings.Repeat("a", snapshotIgnoreBytes+1)), 0600); err != nil {
					t.Fatal(err)
				}
			case "rules":
				if err := os.WriteFile(filepath.Join(config.Workspace, ".ignore"), []byte(strings.Repeat("a\n", snapshotIgnoreRules+1)), 0600); err != nil {
					t.Fatal(err)
				}
			case "directory entries":
				for i := 0; i <= snapshotEntryLimit; i++ {
					if err := os.WriteFile(filepath.Join(config.Workspace, "entry-"+itoaInt(i)), nil, 0600); err != nil {
						t.Fatal(err)
					}
				}
			}
			if got := scanProject(config.Workspace); got != "" {
				t.Fatalf("unbounded snapshot returned %q", got)
			}
		})
	}
}

func TestSnapshotGitWorktreeRelativePaths(t *testing.T) {
	config := promptFixture(t)
	gitdir := filepath.Join(config.Workspace, "metadata", "worktree")
	common := filepath.Join(config.Workspace, "metadata", "common")
	if err := os.MkdirAll(gitdir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(common, "info"), 0700); err != nil {
		t.Fatal(err)
	}
	files := map[string]string{
		".git":                         "gitdir: metadata/worktree\n",
		"metadata/worktree/commondir":  "../common\n",
		"metadata/common/info/exclude": "hidden\nmetadata/\n",
		"hidden":                       "private name",
		"visible.go":                   "data",
		"..visible":                    "safe dot-prefixed name",
	}
	for path, text := range files {
		if err := os.WriteFile(filepath.Join(config.Workspace, path), []byte(text), 0600); err != nil {
			t.Fatal(err)
		}
	}
	got := scanProject(config.Workspace)
	if !strings.Contains(got, "visible.go") || !strings.Contains(got, "..visible") || strings.Contains(got, "- hidden\n") || strings.Contains(got, "metadata/") {
		t.Fatal(got)
	}
	// Ordinary gitdir files without commondir still own their info/exclude.
	if err := os.Remove(filepath.Join(gitdir, "commondir")); err != nil {
		t.Fatal(err)
	}
	if resolved, ok := snapshotGitCommonDir(config.Workspace); !ok || resolved != gitdir {
		t.Fatal(resolved, ok)
	}
}
