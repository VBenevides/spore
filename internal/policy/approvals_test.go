package policy_test

import (
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
)

// approvalFixture must stay in step with the oracle that records the answers.
func approvalFixture(t *testing.T) string {
	t.Helper()
	base, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	root := filepath.Join(base, "a/b")
	must := func(err error) {
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, d := range []string{"ws/.agent-work/sub", "ws/src", "home/.ssh", "home/projects", "out", "state", "ws/.agent-work/dir"} {
		must(os.MkdirAll(filepath.Join(root, d), 0o755))
	}
	must(os.WriteFile(root+"/ws/.agent-work/plan.md", []byte("x"), 0o644))
	must(os.WriteFile(root+"/ws/src/a", []byte("x"), 0o644))
	must(os.Link(root+"/ws/src/a", root+"/ws/.agent-work/hard"))
	must(os.Symlink("../../out", root+"/ws/.agent-work/link"))
	must(os.Symlink("out", root+"/linkout"))
	must(os.Symlink("/etc", root+"/linketc"))
	return root
}

// canonical gives both sides one JSON form.
func canonical(t *testing.T, value any) any {
	data, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	if err := json.Unmarshal(data, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// TestApprovalsMatchRust replays answers of the Rust sources.
func TestApprovalsMatchRust(t *testing.T) {
	path := os.Getenv("APPROVAL_CASES")
	if path == "" {
		path = "testdata/approvals.jsonl"
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	root := approvalFixture(t)
	t.Setenv("HOME", root+"/home")
	// The file holds Rust output. Go error strings differ from it on purpose.
	rustWording := strings.NewReplacer(
		"remain available.", "remain available",
		"_ . @ - :", "_ . @ : -")
	total, failed := 0, 0
	for _, line := range strings.Split(strings.TrimRight(string(data), "\n"), "\n") {
		var c struct {
			In struct {
				Op, Script, Home, Mode, Name, List, Action, File, Value2 string
				Roots, Readonly                                          bool
				Args                                                     map[string]any
				Paths                                                    policy.DenyPaths
				Index                                                    *int
				Value                                                    *string
			}
			Out map[string]any
		}
		line = strings.ReplaceAll(rustWording.Replace(line), "{ROOT}", root)
		if err := json.Unmarshal([]byte(line), &c, json.MatchCaseInsensitiveNames(true)); err != nil {
			t.Fatal(err)
		}
		in := c.In
		text := ""
		if in.Value != nil {
			text = *in.Value
		}
		var got map[string]any
		failure := func(err error) any {
			if err == nil {
				return nil
			}
			return err.Error()
		}
		switch in.Op {
		case "tilde":
			out, err := policy.ExpandTilde(in.Script, in.Home)
			if err != nil {
				got = map[string]any{"error": err.Error()}
			} else {
				got = map[string]any{"ok": out}
			}
		case "authorize":
			mode, _ := policy.ParseMode(in.Mode)
			tools := policy.NewToolPolicy(mode, "bash", "write", "edit", "read")
			if in.Roots {
				tools = tools.WithPlanRoots(root + "/ws")
			}
			err := tools.AuthorizeCall(context.Background(), in.Name, in.Readonly, in.Args)
			got = map[string]any{"error": failure(err)}
		case "conflicts":
			got = map[string]any{"conflicts": harness.PathConflicts(in.Paths, root+"/home")}
		case "edit":
			index := -1
			if in.Index != nil {
				index = *in.Index
			}
			paths, err := harness.EditDenyPaths(root+"/state", in.List, in.Action, index, text)
			if err != nil {
				got = map[string]any{"error": err.Error()}
			} else {
				rows := map[string][]string{"deny_read": paths.DenyRead, "deny_write": paths.DenyWrite,
					"allow_exceptions": paths.AllowExceptions, "writable_roots": paths.WritableRoots}[in.List]
				var warning any
				if w := harness.PathListWarning(paths, in.List); w != "" {
					warning = w
				}
				got = map[string]any{"ok": rows, "warning": warning}
			}
		case "mode":
			if err := os.WriteFile(harness.ApprovalModePath(root+"/state"), []byte(in.File), 0o600); err != nil {
				t.Fatal(err)
			}
			got = map[string]any{"mode": string(harness.LoadApprovalMode(root + "/state"))}
		case "inspect":
			got = map[string]any{"class": nil,
				"dir":  failure(policy.ValidateListDirPath(text)),
				"unit": failure(policy.ValidateSystemctlUnit(text))}
			if class, ok := policy.ClassifyInspection(text); ok {
				got["class"] = class.Kind
			}
		default:
			t.Fatal("unknown op " + in.Op)
		}
		total++
		want := canonical(t, c.Out)
		// A glob error has another text in Go. Both sides reject the row.
		if message, ok := c.Out["error"].(string); ok && strings.Contains(message, "is invalid: ") {
			if have, ok := got["error"].(string); ok && strings.Contains(have, "is invalid: ") {
				continue
			}
		}
		if have := canonical(t, got); !reflect.DeepEqual(have, want) {
			failed++
			if failed <= 10 {
				a, _ := json.Marshal(have)
				t.Errorf("%.300s\n have %.600s", line, a)
			}
		}
	}
	if total == 0 || failed > 0 {
		t.Fatalf("%d of %d cases differ", failed, total)
	}
	t.Logf("%d cases", total)
}
