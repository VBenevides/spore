package tui

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math/rand/v2"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

type completionRow struct {
	Label  string `json:"label"`
	Insert string `json:"insert"`
	Kind   string `json:"kind"`
	Skill  bool   `json:"skill"`
}
type completionView struct {
	Handled  bool            `json:"handled"`
	Open     bool            `json:"open"`
	Matches  []completionRow `json:"matches"`
	Selected int             `json:"selected"`
	Partial  bool            `json:"partial"`
	Query    string          `json:"query"`
	Text     string          `json:"text"`
	Before   string          `json:"before"`
}
type completionSkill struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}
type completionCase struct {
	Text      string            `json:"text"`
	Left      int               `json:"left"`
	Workspace string            `json:"workspace"`
	Efforts   []string          `json:"efforts"`
	Goals     []jsontext.Value  `json:"goals"`
	Skills    []completionSkill `json:"skills"`
	Keys      []string          `json:"keys"`
}

func TestCompletionRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_COMPLETION_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_COMPLETION_HELPER for local Rust completion oracle")
	}
	root := t.TempDir()
	workspace, home := filepath.Join(root, "work"), filepath.Join(root, "home")
	for _, path := range []string{"src/inner", "docs", ".git", "target", "node_modules", "with space", "Ünïcode", ".hidden"} {
		if err := os.MkdirAll(filepath.Join(workspace, path), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	for _, path := range []string{"src/main.rs", "src/Main.go", "src/inner/deep.txt", "docs/a b.md", "with space/x", "README.md", "readme.txt", "Ünïcode/é.txt", ".env", "q\"uote", "it's", "../home/notes.md", "../sibling"} {
		full := filepath.Join(workspace, path)
		_ = os.MkdirAll(filepath.Dir(full), 0o700)
		if err := os.WriteFile(full, nil, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	_ = os.Symlink("src", filepath.Join(workspace, "link"))
	_ = os.Symlink("/", filepath.Join(workspace, "escape"))
	t.Setenv("HOME", home)

	atoms := strings.Split("/|//|@|./|../|~/|@/|model|mode|goal|skill:|mo|se|help|thinking|sandbox|approval-policy|api-proxy|accounts|session|storage|src|main|in|doc|read|with|Ün|é|escape|link|.git|.|..|\"|'|a b| | | |\n|x|set|start|delete|on|off|port|configure|trash|clean|openai|codex|high|yolo|:|-|_", "|")
	keys := []string{"up", "down", "tab", "enter", "esc", "a", "/", " ", "e"}
	goals := []jsontext.Value{jsontext.Value(`{"name":"ship","title":"Ship"}`), jsontext.Value(`{"name":"review-all"}`), jsontext.Value(`{"name":"bad name"}`)}
	skills := []completionSkill{{"bug-analysis", "find bugs"}, {"model-notes", "about models"}, {"ste-writing", "écrire"}}
	for seed := range 10 {
		rng := rand.New(rand.NewPCG(uint64(seed), 11))
		var cases []completionCase
		var expected [][]completionView
		var stream bytes.Buffer
		for range 2000 {
			c := completionCase{Workspace: workspace, Efforts: []string{"low", "high", "max"}, Goals: goals, Skills: skills}
			for range 1 + rng.IntN(5) {
				c.Text += atoms[rng.IntN(len(atoms))]
			}
			if rng.IntN(4) == 0 {
				c.Left = rng.IntN(len([]rune(c.Text)) + 1)
			}
			for range rng.IntN(4) {
				c.Keys = append(c.Keys, keys[rng.IntN(len(keys))])
			}
			e, completion := &Editor{}, &Completion{}
			typeEditor(e, c.Text)
			for range c.Left {
				e.Left(false)
			}
			state := &ClientState{}
			state.Snapshot = map[string]jsontext.Value{"workspace": jsontext.Value(`"` + workspace + `"`), "reasoning_efforts": jsontext.Value(`["low","high","max"]`)}
			state.GoalTemplates = goals
			for _, skill := range skills {
				state.Skills = append(state.Skills, SkillSpec{skill.Name, skill.Description, true})
			}
			view := func(handled bool) completionView {
				v := completionView{Handled: handled, Open: completion.IsOpen(), Matches: []completionRow{}, Text: e.Text(), Before: e.BeforeCursor()}
				if v.Open {
					for _, m := range completion.Matches {
						v.Matches = append(v.Matches, completionRow{m.Label, m.Insert, m.KindLabel(), m.IsSkill})
					}
					v.Selected, v.Partial, v.Query = completion.Selected, completion.Partial, completion.Query
				}
				return v
			}
			completion.RefreshForState(e, true, state)
			views := []completionView{view(false)}
			named := map[string]KeyCode{"up": KeyUp, "down": KeyDown, "tab": KeyTab, "enter": KeyEnter, "esc": KeyEsc}
			for _, name := range c.Keys {
				key, ok := Key{Code: named[name]}, named[name] != KeyNone
				if !ok {
					key = CharKey([]rune(name)[0], 0)
				}
				handled := completion.HandleKey(key, e)
				if !handled && !ok {
					e.Insert(key.Rune)
				}
				completion.RefreshForState(e, true, state)
				views = append(views, view(handled))
			}
			raw, err := json.Marshal(c)
			if err != nil {
				t.Fatal(err)
			}
			stream.Write(append(raw, '\n'))
			cases, expected = append(cases, c), append(expected, views)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
		cmd := exec.CommandContext(ctx, helper)
		cmd.Stdin = &stream
		output, err := cmd.Output()
		cancel()
		if err != nil {
			t.Fatal(seed, err)
		}
		scanner := bufio.NewScanner(bytes.NewReader(output))
		scanner.Buffer(make([]byte, 4096), 16<<20)
		failures, i := 0, 0
		for ; scanner.Scan(); i++ {
			var got []completionView
			if err := json.Unmarshal(scanner.Bytes(), &got); err != nil {
				t.Fatal(err)
			}
			for j := range got {
				if !reflect.DeepEqual(got[j], expected[i][j]) {
					show := func(s completionView) string {
						raw, _ := json.Marshal(s)
						return strings.ReplaceAll(string(raw), root, "$R")
					}
					t.Errorf("seed %d case %d text=%q left=%d keys=%q step %d\nRust=%.600s\nGo=  %.600s", seed, i, cases[i].Text, cases[i].Left, cases[i].Keys, j, show(got[j]), show(expected[i][j]))
					failures++
					break
				}
			}
			if failures > 5 {
				t.FailNow()
			}
		}
		if i != len(cases) {
			t.Fatal(seed, "results", i)
		}
	}
}
