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

type vimPress struct {
	K    string `json:"k"`
	Ctrl bool   `json:"ctrl"`
}
type vimState struct {
	Handled  bool    `json:"handled"`
	Mode     string  `json:"mode"`
	Text     string  `json:"text"`
	Before   string  `json:"before"`
	Selected *string `json:"selected"`
	Command  *string `json:"command"`
	Yank     *string `json:"yank"`
	Notice   *string `json:"notice"`
	Recalled bool    `json:"recalled"`
}

func TestVimRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_VIM_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_VIM_HELPER for local Rust Vim oracle")
	}
	named := map[string]KeyCode{"esc": KeyEsc, "enter": KeyEnter, "backspace": KeyBackspace, "up": KeyUp, "down": KeyDown, "left": KeyLeft, "right": KeyRight}
	keys := strings.Split("h j k l w b e W B E 0 ^ $ g G f F t T ; , i I a A o O s S c C d D y Y p P x X r R J u v V . : % 1 2 3 0 ~ < > ( ) { } \" ' [ ] q m n N z _ - + | é 🐈", " ")
	keys = append(keys, " ", "esc", "esc", "esc", "enter", "backspace", "up", "down", "left", "right")
	texts := []string{"", "one two three", "  a_b, (c) [d] {e}\n\"f g\" 'h' `i`\n\nlast line", "héllo 🐈 wörld\n中文 字\n", "aaaa\nbb\ncccccc\nd", strings.Repeat("word ", 30)}
	for seed := range 20 {
		rng := rand.New(rand.NewPCG(uint64(seed), 7))
		type input struct {
			Text  string     `json:"text"`
			Width int        `json:"width"`
			Keys  []vimPress `json:"keys"`
		}
		var cases []input
		var expected [][]vimState
		var stream bytes.Buffer
		for range 2000 {
			c := input{Text: texts[rng.IntN(len(texts))], Width: 1 + rng.IntN(20)}
			vim, e := &Vim{}, &Editor{}
			typeEditor(e, c.Text)
			e.Remember()
			e.Clear()
			typeEditor(e, c.Text)
			e.BufferStart(false)
			vim.SetComposerWidth(c.Width)
			var states []vimState
			for range 1 + rng.IntN(30) {
				press := vimPress{K: keys[rng.IntN(len(keys))], Ctrl: rng.IntN(25) == 0}
				c.Keys = append(c.Keys, press)
				var key Key
				mods := KeyModifier(0)
				if press.Ctrl {
					mods = KeyModCtrl
				}
				if code, ok := named[press.K]; ok {
					key = Key{Code: code, Mods: mods}
				} else {
					key = CharKey([]rune(press.K)[0], mods)
					key.Shift = false
				}
				s := vimState{Handled: vim.Key(key, e), Mode: vim.Mode().Label(), Text: e.Text(), Before: e.BeforeCursor()}
				if v, ok := e.SelectedText(); ok {
					s.Selected = &v
				}
				if v, ok := vim.CommandLine(); ok {
					s.Command = &v
				}
				if v, ok := vim.TakeClipboardYank(); ok {
					s.Yank = &v
				}
				if v, ok := vim.TakeNotice(); ok {
					s.Notice = &v
				}
				s.Recalled = vim.TakeHistoryRecall()
				states = append(states, s)
			}
			raw, err := json.Marshal(c)
			if err != nil {
				t.Fatal(err)
			}
			stream.Write(append(raw, '\n'))
			cases, expected = append(cases, c), append(expected, states)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
		cmd := exec.CommandContext(ctx, helper)
		cmd.Stdin = &stream
		output, err := cmd.Output()
		cancel()
		if err != nil {
			t.Fatal(seed, err)
		}
		scanner := bufio.NewScanner(bytes.NewReader(output))
		scanner.Buffer(make([]byte, 4096), 8<<20)
		failures := 0
		i := 0
		for ; scanner.Scan(); i++ {
			var got []vimState
			if err := json.Unmarshal(scanner.Bytes(), &got); err != nil {
				t.Fatal(err)
			}
			for j := range got {
				if !reflect.DeepEqual(got[j], expected[i][j]) {
					show := func(s vimState) string { raw, _ := json.Marshal(s); return string(raw) }
					t.Errorf("seed %d case %d text=%q width=%d keys=%v\nRust=%s\nGo=  %s", seed, i, cases[i].Text, cases[i].Width, cases[i].Keys[:j+1], show(got[j]), show(expected[i][j]))
					failures++
					break
				}
			}
			if failures > 4 {
				t.FailNow()
			}
		}
		if i != len(cases) {
			t.Fatal(seed, "results", i)
		}
	}
}
