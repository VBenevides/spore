package policy

import (
	"bufio"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
)

// guardFixture must stay in step with the oracle that records the answers.
func guardFixture(t *testing.T) string {
	t.Helper()
	base, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	// Some commands climb above the root. {BASE} stands for this directory.
	root := filepath.Join(base, "a/b/c")
	for _, d := range []string{"ws/src", "ws/.git", "ws/downloads", "ro", "rw", "home/.ssh", "home/.spore/auth", "out"} {
		if err := os.MkdirAll(filepath.Join(root, d), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	for _, f := range []string{"ws/src/a.rs", "ws/.env", "ws/.env.example", "ws/.git/config", "ws/notes.txt",
		"home/.ssh/id_rsa", "home/.spore/auth.json", "home/readme", "out/data", "ro/doc",
		"ws/key.pem", "ws/downloads/x.sh"} {
		if err := os.WriteFile(filepath.Join(root, f), []byte("x\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	for name, target := range map[string]string{"ws/link_out": "../out", "ws/link_ssh": "../home/.ssh",
		"ws/dangling": "../home/.ssh/new", "ws/loop": "loop", "ws/chain": "dangling",
		"ws/envlink": ".env", "ws/downloads/l": "../../out"} {
		if err := os.Symlink(target, filepath.Join(root, name)); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func fixtureGuard(t *testing.T, root string, download bool) *Guard {
	t.Helper()
	policy := DefaultGuardPolicy()
	policy.Workspace = root + "/ws"
	policy.ReadOnlyRoots = []string{root + "/ro"}
	policy.WritableRoots = []string{root + "/rw"}
	policy.Home = root + "/home"
	if download {
		policy.DownloadDir = root + "/ws/downloads"
	}
	guard, err := NewGuard(policy)
	if err != nil {
		t.Fatal(err)
	}
	return guard
}

func decisionMap(d Decision) map[string]any {
	out := map[string]any{"action": string(d.Action)}
	switch d.Action {
	case GuardDeny:
		out["reason"] = d.Reason
	case GuardAsk:
		list := func(values []string) []any {
			items := []any{}
			for _, v := range values {
				items = append(items, v)
			}
			return items
		}
		out["risk"] = float64(d.Ask.Risk)
		out["reasons"] = list(d.Ask.Reasons)
		out["operations"] = list(d.Ask.Operations)
		out["rule"] = d.Ask.MatchedRule
	}
	return out
}

// acceptWordCheck applies the one accepted difference. Go denies a command with
// broken syntax that names a denied path. Rust asks or allows for some of them.
func acceptWordCheck(want, got map[string]any) bool {
	lax, _ := want["lax"].(map[string]any)
	accepted := false
	for _, mode := range []string{"off", "lax", "strict"} {
		have, _ := got[mode].(map[string]any)
		before, _ := want[mode].(map[string]any)
		reason, _ := have["reason"].(string)
		if have["action"] != "deny" || before["action"] == "deny" || !strings.HasSuffix(reason, shellLimit) {
			continue
		}
		reasons, _ := lax["reasons"].([]any)
		if slices.Contains(reasons, any(unparsedSyntax)) {
			got[mode], accepted = want[mode], true
		}
	}
	return accepted
}

// TestGuardMatchesRust replays answers of the Rust policy crate. Set
// GUARD_CASES to replay another recording.
func TestGuardMatchesRust(t *testing.T) {
	for _, name := range []string{"HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"} {
		t.Setenv(name, "")
	}
	path := os.Getenv("GUARD_CASES")
	if path == "" {
		path = "testdata/guard.jsonl"
	}
	file, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := file.Close(); err != nil {
			t.Error(err)
		}
	}()
	root := guardFixture(t)
	t.Setenv("HOME", root+"/home")
	plain, folder := fixtureGuard(t, root, false), fixtureGuard(t, root, true)

	lines := bufio.NewScanner(file)
	lines.Buffer(nil, 1<<22)
	total, failed, stricter := 0, 0, 0
	for lines.Scan() {
		var c struct {
			In struct {
				Command  *string `json:"command"`
				Tool     string  `json:"tool"`
				Path     any     `json:"path"`
				Download bool    `json:"download"`
			} `json:"in"`
			Out map[string]any `json:"out"`
		}
		line := strings.NewReplacer("{ROOT}", root, "{BASE}", strings.TrimSuffix(root, "/a/b/c")).Replace(lines.Text())
		if err := json.Unmarshal([]byte(line), &c); err != nil {
			t.Fatal(err)
		}
		total++
		guard := plain
		if c.In.Download {
			guard = folder
		}
		got := map[string]any{}
		for _, mode := range []ApprovalMode{ApprovalOff, ApprovalLax, ApprovalStrict} {
			guard.SetApprovalPolicy(mode)
			var d Decision
			if c.In.Command == nil {
				d = guard.CheckFileTool(c.In.Tool, map[string]any{"path": c.In.Path})
			} else {
				d = guard.CheckCommand(*c.In.Command)
			}
			got[string(mode)] = decisionMap(d)
		}
		if c.In.Command != nil {
			got["readonly"] = guard.CommandReadOnly(*c.In.Command)
			got["download"] = RequiresDownloadApproval(*c.In.Command)
			got["loopback"] = LoopbackDownload(*c.In.Command)
		}
		if acceptWordCheck(c.Out, got) {
			stricter++
		}
		if !reflect.DeepEqual(got, c.Out) {
			failed++
			if report := os.Getenv("GUARD_REPORT"); report != "" {
				appendDifference(t, report, c.In.Command, c.Out, got)
			}
			if failed <= 8 {
				want, _ := json.Marshal(c.Out, json.Deterministic(true))
				have, _ := json.Marshal(got, json.Deterministic(true))
				t.Errorf("%s\n want %s\n have %s", lines.Text()[:min(200, len(lines.Text()))], want, have)
			}
		}
	}
	if total == 0 || failed > 0 {
		t.Fatalf("%d of %d cases differ", failed, total)
	}
	t.Logf("%d cases, %d stricter on broken syntax", total, stricter)
}

func appendDifference(t *testing.T, path string, command *string, want, have map[string]any) {
	t.Helper()
	out, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := out.Close(); err != nil {
			t.Error(err)
		}
	}()
	line, err := json.Marshal(map[string]any{"command": command, "want": want, "have": have})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := out.Write(append(line, '\n')); err != nil {
		t.Fatal(err)
	}
}

type patternCase struct {
	In struct {
		Glob     *string  `json:"glob"`
		Rule     *string  `json:"rule"`
		Paths    []string `json:"paths"`
		Commands []string `json:"commands"`
	} `json:"in"`
	Out struct {
		Error *string `json:"error"`
		Match []bool  `json:"match"`
	} `json:"out"`
}

// TestPatternsMatchRust replays glob answers of the Rust globset crate. The
// error text of the crate is not compared, only that both sides reject.
func TestPatternsMatchRust(t *testing.T) {
	root := guardFixture(t)
	for _, name := range []string{"glob", "rule"} {
		path := os.Getenv("PATTERN_CASES")
		if path == "" {
			path = "testdata"
		}
		data, err := os.ReadFile(filepath.Join(path, name+".jsonl"))
		if err != nil {
			t.Fatal(err)
		}
		total, failed := 0, 0
		for _, line := range strings.Split(strings.TrimRight(string(data), "\n"), "\n") {
			var c patternCase
			line = strings.ReplaceAll(line, "{ROOT}", root)
			if err := json.Unmarshal([]byte(line), &c); err != nil {
				t.Fatal(err)
			}
			total++
			var got []bool
			var failure error
			if c.In.Glob != nil {
				paths := DenyPaths{DenyRead: []string{*c.In.Glob}}
				matcher, err := NewDenyMatcher(paths, root+"/home")
				failure = err
				if err == nil {
					for _, p := range c.In.Paths {
						_, denied := matcher.Check(p, Read)
						got = append(got, denied)
					}
				}
			} else {
				policy := DefaultGuardPolicy()
				policy.Workspace, policy.Home = root+"/ws", root+"/home"
				policy.BashDeny = []string{*c.In.Rule}
				guard, err := NewGuard(policy)
				failure = err
				if err == nil {
					for _, command := range c.In.Commands {
						d := guard.CheckCommand(command)
						got = append(got, d.Action == GuardAsk && slices.ContainsFunc(d.Ask.Reasons, func(r string) bool {
							return strings.HasPrefix(r, "hard-denied")
						}))
					}
				}
			}
			if (failure != nil) != (c.Out.Error != nil) || (failure == nil && !slices.Equal(got, c.Out.Match)) {
				failed++
				if failed <= 5 {
					t.Errorf("%s: got %v %v", line, got, failure)
				}
			}
		}
		if total == 0 || failed > 0 {
			t.Errorf("%s: %d of %d cases differ", name, failed, total)
		}
		t.Logf("%s: %d cases", name, total)
	}
}
