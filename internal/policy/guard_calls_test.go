package policy

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

type recordedEntry struct {
	Path string `json:"path"`
	Link string `json:"link"`
	Dir  bool   `json:"dir"`
	Text string `json:"text"`
}

func buildTree(t *testing.T, entries []recordedEntry) {
	t.Helper()
	for _, entry := range entries {
		var err error
		switch {
		case entry.Link != "":
			err = os.Symlink(entry.Link, entry.Path)
		case entry.Dir:
			err = os.MkdirAll(entry.Path, 0o755)
		default:
			err = os.WriteFile(entry.Path, []byte(entry.Text), 0o644)
		}
		if err != nil {
			t.Fatal(err)
		}
	}
}

// TestGuardMatchesRustTests replays each guard call of the Rust unit tests with
// the same policy and fixture tree. The "test" field names the Rust test.
func TestGuardMatchesRustTests(t *testing.T) {
	for _, name := range []string{"HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"} {
		t.Setenv(name, "")
	}
	data, err := os.ReadFile("testdata/guard_calls.jsonl")
	if err != nil {
		t.Fatal(err)
	}
	base, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	home := filepath.Join(base, "home")
	t.Setenv("HOME", home)
	// {UP} is a relative path that climbs to the root and back to base.
	replace := strings.NewReplacer("{BASE}", base, "{UP}", strings.Repeat("../", 32)+strings.TrimPrefix(base, "/"))
	lines := strings.Split(strings.TrimSpace(replace.Replace(string(data))), "\n")
	var trees [][]recordedEntry
	if err := json.Unmarshal([]byte(lines[0]), &trees); err != nil {
		t.Fatal(err)
	}
	built := -1
	for _, line := range lines[1:] {
		var c struct {
			Kind      string         `json:"kind"`
			Test      string         `json:"test"`
			Policy    jsontext.Value `json:"policy"`
			Mode      int            `json:"mode"`
			Command   string         `json:"command"`
			Tool      string         `json:"tool"`
			Arguments map[string]any `json:"arguments"`
			Out       map[string]any `json:"out"`
			Strict    map[string]any `json:"strict"`
			Tree      int            `json:"tree"`
		}
		if err := json.Unmarshal([]byte(line), &c); err != nil {
			t.Fatal(err)
		}
		if c.Tree != built {
			for _, name := range []string{"tmp", "home"} {
				if err := os.RemoveAll(filepath.Join(base, name)); err != nil {
					t.Fatal(err)
				}
				if err := os.MkdirAll(filepath.Join(base, name), 0o755); err != nil {
					t.Fatal(err)
				}
			}
			buildTree(t, trees[c.Tree])
			built = c.Tree
		}
		var policy GuardPolicy
		if err := json.Unmarshal(c.Policy, &policy); err != nil {
			t.Fatal(c.Test, err)
		}
		guard, err := NewGuard(policy)
		if err != nil {
			t.Fatal(c.Test, err)
		}
		guard.SetApprovalPolicy([]ApprovalMode{ApprovalOff, ApprovalLax, ApprovalStrict}[c.Mode])
		check := func(want map[string]any, decision Decision) {
			encoded, err := json.Marshal(decisionMap(decision))
			if err != nil {
				t.Fatal(err)
			}
			var got map[string]any
			if err := json.Unmarshal(encoded, &got); err != nil {
				t.Fatal(err)
			}
			if rule, present := want["rule"]; present && rule == nil && got["rule"] == "" {
				got["rule"] = nil
			}
			if !reflect.DeepEqual(want, got) {
				t.Errorf("%s mode %d %s%s %v\nRust=%v\nGo=  %v", c.Test, c.Mode, c.Command, c.Tool, c.Arguments, want, got)
			}
		}
		switch c.Kind {
		case "file":
			check(c.Out, guard.CheckFileTool(c.Tool, c.Arguments))
		case "preview":
			lax, strict := guard.PreviewCommand(c.Command)
			check(c.Out, lax)
			check(c.Strict, strict)
		default:
			check(c.Out, guard.CheckCommand(c.Command))
		}
	}
	t.Log(len(lines)-1, "calls,", len(trees), "trees")
}
