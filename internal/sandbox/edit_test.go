package sandbox

import (
	"bufio"
	"cmp"
	"context"
	"encoding/json/v2"
	"errors"
	"maps"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// The fixture holds edits that the Rust backend ran. EDIT_CASES selects another
// file of cases.
func TestVerifiedEditMatchesRust(t *testing.T) {
	file, err := os.Open(cmp.Or(os.Getenv("EDIT_CASES"), "testdata/edits.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	lines := bufio.NewScanner(file)
	lines.Buffer(nil, 1<<26)
	type result struct {
		Stdout   string `json:"stdout"`
		Stderr   string `json:"stderr"`
		ExitCode int    `json:"exit_code"`
		Error    string `json:"error"`
	}
	total, bad := 0, 0
	for lines.Scan() {
		var line struct {
			In struct {
				Files map[string]string `json:"files"`
				Op    Operation         `json:"op"`
			} `json:"in"`
			Out struct {
				Result result            `json:"result"`
				Files  map[string]string `json:"files"`
			} `json:"out"`
		}
		if err := json.Unmarshal(lines.Bytes(), &line); err != nil {
			t.Fatal(err)
		}
		total++
		workspace := t.TempDir()
		for name, content := range line.In.Files {
			if err := os.WriteFile(filepath.Join(workspace, name), []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		profile := &Profile{Workspace: workspace}
		var output Output
		if line.In.Op.Kind == OpVerifiedEditFiles {
			output, err = editFiles(profile, line.In.Op.Files, stopped(context.Background()))
		} else {
			output, err = fileOperation(profile, line.In.Op)
		}
		got := result{Stdout: output.Stdout, Stderr: output.Stderr, ExitCode: output.ExitCode}
		if err != nil {
			got = result{Error: err.Error()}
		}
		after := map[string]string{}
		entries, _ := os.ReadDir(workspace)
		for _, entry := range entries {
			data, _ := os.ReadFile(filepath.Join(workspace, entry.Name()))
			after[entry.Name()] = string(data)
		}
		if got != line.Out.Result || !maps.Equal(after, line.Out.Files) {
			if bad++; bad <= 4 {
				want := line.Out.Result
				t.Logf("case %d\n  rust %.400q %.400q %.400q %d\n  go   %.400q %.400q %.400q %d\n  files equal %v", total,
					want.Error, want.Stdout, want.Stderr, want.ExitCode, got.Error, got.Stdout, got.Stderr, got.ExitCode, maps.Equal(after, line.Out.Files))
			}
		}
	}
	if bad != 0 || total == 0 {
		t.Error(bad, "of", total, "differ")
	}
}

func editCase(t *testing.T, names ...string) (*Profile, []Operation) {
	t.Helper()
	profile := &Profile{Workspace: t.TempDir()}
	var files []Operation
	for _, name := range names {
		if err := os.WriteFile(filepath.Join(profile.Workspace, name), []byte("old\n"), 0o644); err != nil {
			t.Fatal(err)
		}
		files = append(files, Operation{Kind: OpVerifiedEdit, Path: name, OldText: "old", NewText: "new",
			ExpectedSHA256: digest([]byte("old\n")), ReadStart: 1, ReadEnd: 1})
	}
	return profile, files
}

func content(t *testing.T, profile *Profile, name string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(profile.Workspace, name))
	if err != nil {
		return ""
	}
	return string(data)
}

func TestInterruptedEditBatch(t *testing.T) {
	for _, cancel := range []bool{true, false} {
		profile, files := editCase(t, "a", "b")
		calls := 0
		output, err := editFiles(profile, files, func() bool {
			if calls++; calls == 4 {
				if cancel {
					return true
				}
				testutil.Check(t, os.WriteFile(filepath.Join(profile.Workspace, "b"), []byte("external\n"), 0o644))
			}
			return false
		})
		want, rest := 1, "external\n"
		if cancel {
			want, rest = 130, "old\n"
		}
		if err != nil || output.ExitCode != want || !strings.Contains(output.Stdout, "Batch-Partial: true") ||
			!strings.Contains(output.Stdout, "File-Index: 0") || strings.Contains(output.Stdout, "File-Index: 1") {
			t.Error(err, output)
		}
		if content(t, profile, "a") != "new\n" || content(t, profile, "b") != rest {
			t.Error(content(t, profile, "a"), content(t, profile, "b"))
		}
	}
	profile, files := editCase(t, "a")
	if _, err := editFiles(profile, files, func() bool { return true }); !errors.Is(err, ErrCancelled) || content(t, profile, "a") != "old\n" {
		t.Error(err)
	}
}

// A failed write restores the original and removes the backup.
func TestEditRollback(t *testing.T) {
	profile, files := editCase(t, "a")
	edit, err := prepareEdit(profile, files[0])
	if err != nil {
		t.Fatal(err)
	}
	defer unlock(edit.verified.file)
	if _, err := prepareEdit(profile, files[0]); err == nil || !strings.Contains(err.Error(), "file is busy") {
		t.Error(err)
	}
	err = edit.verified.commit(edit.edited, func(file *os.File, data []byte) error {
		if content(t, profile, ".a.spore-edit-backup") != "old\n" {
			t.Error("no backup")
		}
		testutil.Write(t, file, data[:2])
		return errors.New("disk full")
	})
	if err == nil || !strings.Contains(err.Error(), "original file was restored: disk full") {
		t.Error(err)
	}
	if content(t, profile, "a") != "old\n" || content(t, profile, ".a.spore-edit-backup") != "" {
		t.Error(content(t, profile, "a"))
	}
}

func TestEditRefusesLinksAndModes(t *testing.T) {
	profile, files := editCase(t, "a")
	if err := os.Symlink("a", filepath.Join(profile.Workspace, "link")); err != nil {
		t.Fatal(err)
	}
	files[0].Path = "link"
	if _, err := fileOperation(profile, files[0]); !errors.Is(err, ErrDenied) {
		t.Error(err)
	}
	files[0].Path = "a"
	testutil.Check(t, os.Chmod(filepath.Join(profile.Workspace, "a"), 0o444))
	if _, err := fileOperation(profile, files[0]); err == nil {
		t.Error(err)
	}
	if content(t, profile, "a") != "old\n" {
		t.Error("changed")
	}
}
