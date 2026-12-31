package sandbox

import (
	"bufio"
	"cmp"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// The fixture holds searches that the Rust backend ran. SEARCH_CASES selects
// another file of cases.
func TestSearchMatchesRust(t *testing.T) {
	file, err := os.Open(cmp.Or(os.Getenv("SEARCH_CASES"), "testdata/search.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	lines := bufio.NewScanner(file)
	lines.Buffer(nil, 1<<26)
	total, bad := 0, 0
	for lines.Scan() {
		var line struct {
			In struct {
				Files map[string]string `json:"files"`
				Links map[string]string `json:"links"`
				Op    Operation         `json:"op"`
			} `json:"in"`
			Out struct {
				Result struct {
					Stdout string `json:"stdout"`
					Error  string `json:"error"`
				} `json:"result"`
			} `json:"out"`
		}
		if err := json.Unmarshal(lines.Bytes(), &line); err != nil {
			t.Fatal(err)
		}
		total++
		workspace := t.TempDir()
		for name, content := range line.In.Files {
			path := filepath.Join(workspace, name)
			if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		for name, target := range line.In.Links {
			testutil.Check(t, os.Symlink(target, filepath.Join(workspace, name)))
		}
		output, err := runSearch(&Profile{Workspace: workspace}, line.In.Op, stopped())
		message := ""
		if err != nil {
			message = err.Error()
		}
		if want := line.Out.Result; output.Stdout != want.Stdout || message != want.Error {
			if kind := os.Getenv("SEARCH_BAD"); kind != "" {
				f, _ := os.OpenFile(kind, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
				entry, _ := json.Marshal(map[string]any{"want": want.Error + want.Stdout, "got": message + output.Stdout, "i": total})
				testutil.Write(t, f, append(entry, '\n'))
				testutil.Close(t, f)
			}
			if bad++; bad <= 5 {
				input, _ := json.Marshal(line.In, json.Deterministic(true))
				t.Logf("case %d %.900s\n  rust %.600s %s\n  go   %.600s %s", total, input, want.Stdout, want.Error, output.Stdout, message)
			}
		}
	}
	if bad != 0 || total == 0 {
		t.Error(bad, "of", total, "differ")
	}
}
