package tui

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/v2"
	"math/rand/v2"
	"os"
	"os/exec"
	"reflect"
	"strings"
	"testing"
	"time"
)

type editorAction struct {
	Op     string `json:"op"`
	Text   string `json:"text"`
	Extend bool   `json:"extend"`
}
type editorView struct {
	Text     string  `json:"text"`
	Before   string  `json:"before"`
	Expanded string  `json:"expanded"`
	Selected *string `json:"selected"`
	Kill     string  `json:"kill"`
}

func applyEditorAction(e *Editor, a editorAction) {
	switch a.Op {
	case "insert":
		typeEditor(e, a.Text)
	case "paste":
		_ = e.InsertPaste(a.Text)
	case "left":
		e.Left(a.Extend)
	case "right":
		e.Right(a.Extend)
	case "home":
		e.Home(a.Extend)
	case "end":
		e.End(a.Extend)
	case "start":
		e.BufferStart(a.Extend)
	case "finish":
		e.BufferEnd(a.Extend)
	case "word_left":
		e.WordLeft(a.Extend)
	case "word_right":
		e.WordRight(a.Extend)
	case "up":
		e.Up(a.Extend)
	case "down":
		e.Down(a.Extend)
	case "delete":
		e.Delete()
	case "backspace":
		e.Backspace()
	case "select_all":
		e.SelectAll()
	case "kill_left":
		e.KillWordLeft()
	case "kill_right":
		e.KillWordRight()
	case "kill_start":
		e.KillToLineStart()
	case "kill_end":
		e.KillToLineEnd()
	case "yank":
		e.Yank()
	case "undo":
		e.Undo()
	case "redo":
		e.Redo()
	case "remember":
		e.Remember()
	case "previous":
		e.PreviousHistory()
	case "next":
		e.NextHistory()
	case "clear":
		e.Clear()
	}
}
func TestEditorRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_EDITOR_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_EDITOR_HELPER for local Rust editor oracle")
	}
	rng := rand.New(rand.NewPCG(64, 256))
	ops := []string{"insert", "paste", "left", "right", "home", "end", "start", "finish", "word_left", "word_right", "up", "down", "delete", "backspace", "select_all", "kill_left", "kill_right", "kill_start", "kill_end", "yank", "undo", "redo", "remember", "previous", "next", "clear"}
	texts := []string{"a", "🐈", "é", "कवि", "中\n字", "_thing 9, !", "\r\na\r", "[marker]", strings.Repeat("é ", 501)}
	cases := make([][]editorAction, 200)
	var input bytes.Buffer
	expected := make([][]editorView, len(cases))
	for i := range cases {
		var e Editor
		for range 64 {
			a := editorAction{ops[rng.IntN(len(ops))], texts[rng.IntN(len(texts))], rng.IntN(2) == 1}
			// The Rust editor can retain an out-of-bounds selection anchor
			// after deleting with an empty shift selection. Test that safety
			// correction separately instead of crashing the reference process.
			if e.anchored && !e.HasSelection() {
				a = editorAction{Op: "right"}
			}
			cases[i] = append(cases[i], a)
			applyEditorAction(&e, a)
			v := editorView{Text: e.Text(), Before: e.BeforeCursor(), Expanded: e.ExpandedText(), Kill: e.KillText()}
			if selected, ok := e.SelectedText(); ok {
				v.Selected = &selected
			}
			expected[i] = append(expected[i], v)
		}
		raw, err := json.Marshal(map[string]any{"actions": cases[i]})
		if err != nil {
			t.Fatal(err)
		}
		input.Write(raw)
		input.WriteByte('\n')
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper)
	cmd.Stdin = &input
	output, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	scanner := bufio.NewScanner(bytes.NewReader(output))
	scanner.Buffer(make([]byte, 4096), 8<<20)
	i := 0
	for scanner.Scan() {
		if i >= len(cases) {
			t.Fatal("extra oracle result")
		}
		var got []editorView
		if err := json.Unmarshal(scanner.Bytes(), &got); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(got, expected[i]) {
			for j := range got {
				if j >= len(expected[i]) || !reflect.DeepEqual(got[j], expected[i][j]) {
					t.Fatalf("case %d step %d actions=%+v\nRust=%+v\nGo=%+v", i, j, cases[i][:j+1], got[j], expected[i][j])
				}
			}
			t.Fatal("result length mismatch")
		}
		i++
	}
	if scanner.Err() != nil || i != len(cases) {
		t.Fatal(i, scanner.Err())
	}
}
