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
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestCommandsRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_COMMANDS_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_COMMANDS_HELPER for local Rust command oracle")
	}
	names := []string{"/skill:x", "/skill:format-comm", "/skill:format-commit", "/nothing", "/format", "/bug", "/job", "/", "/ses", "/hlp"}
	for _, spec := range CommandSpecs {
		names = append(names, spec.Name, spec.Name, spec.Name)
		names = append(names, spec.Aliases...)
	}
	words := strings.Split("on off auto 1 0 2 -1 99999999999999999999 high low max default s2 openai codex opencode-go nothing set clear status start stop pause resume list delete complete templates template save update show add remove favorite trash restore port configure logs models key refresh clean plan act strict guarded permissive yolo reset none bubblewrap a/b é \"q q\" --x name=v", " ")
	rng := rand.New(rand.NewPCG(5, 9))
	type input struct {
		Text     string         `json:"text"`
		Busy     bool           `json:"busy"`
		Snapshot map[string]any `json:"snapshot"`
	}
	snapshot := map[string]any{"session": "s1", "provider": "openai", "model": "m", "mode": "act", "reasoning_efforts": []string{"low", "high"}, "reasoning_effort": "low", "page": map[string]any{"index": 1, "total": 3}}
	var cases []input
	var stream bytes.Buffer
	for range 8000 {
		c := input{Text: names[rng.IntN(len(names))], Busy: rng.IntN(6) == 0, Snapshot: snapshot}
		for range rng.IntN(5) {
			c.Text += " " + words[rng.IntN(len(words))]
		}
		// Directives can follow or surround prompt text.
		if rng.IntN(3) == 0 {
			c.Text = []string{"do it ", "do it\n", "a/b ", "say \"", "`", "```\n", "  ", ". "}[rng.IntN(8)] + c.Text
			if rng.IntN(3) == 0 {
				c.Text += []string{" now", "\nnow", " /compact", " /plan", " /skill:x", "`", "\n```"}[rng.IntN(7)]
			}
		}
		raw, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		stream.Write(append(raw, '\n'))
		cases = append(cases, c)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 200*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper)
	cmd.Stdin = &stream
	output, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	scanner := bufio.NewScanner(bytes.NewReader(output))
	canvas := viewportScreen(t, 80, 24).Screen
	seen := map[string]int{}
	compared := 0
	i := 0
	for ; scanner.Scan(); i++ {
		var want struct {
			Command map[string]any `json:"command"`
			Error   *string        `json:"error"`
		}
		if err := json.Unmarshal(scanner.Bytes(), &want); err != nil {
			t.Fatal(err)
		}
		sender := &recordingSender{}
		a := newApp(canvas, sender, nil)
		a.state.Ready = true
		a.state.Snapshot = map[string]jsontext.Value{}
		a.goalSession = "s1"
		a.settingsAsked = true
		a.state.Capabilities = map[string]bool{"exec": true}
		for key, value := range snapshot {
			raw, _ := json.Marshal(value)
			a.state.Snapshot[key] = jsontext.Value(raw)
		}
		for _, name := range []string{"format-commit", "bug-analysis", "x"} {
			a.state.Skills = append(a.state.Skills, SkillSpec{Name: name, ModelInvocable: true})
		}
		a.state.Busy = cases[i].Busy
		a.enter(cases[i].Text)
		var got map[string]any
		if len(sender.commands) > 0 {
			raw, err := protocol.Encode(protocol.Request{JSONRPC: "2.0", ID: "1", Command: sender.commands[0]})
			if err != nil {
				t.Fatal(err)
			}
			if err := json.Unmarshal(raw, &got); err != nil {
				t.Fatal(err)
			}
			delete(got, "jsonrpc")
			delete(got, "id")
		}
		problem := ""
		switch {
		case want.Command != nil && !reflect.DeepEqual(got, want.Command):
			problem = "command"
		case want.Command == nil && want.Error != nil && got != nil:
			problem = "sent after error"
		case want.Error != nil && !slices.Contains(a.state.Notes, *want.Error):
			problem = "error text"
			got = map[string]any{"notes": a.state.Notes}
		case want.Command == nil && want.Error == nil && got != nil:
			problem = "sent for a local command"
		}
		if want.Command != nil {
			compared++
		}
		key := strings.Fields(cases[i].Text)[0] + " " + problem
		if problem != "" {
			if seen[key]++; seen[key] == 1 {
				raw, _ := json.Marshal(got, json.Deterministic(true))
				expect, _ := json.Marshal(want, json.Deterministic(true))
				t.Errorf("%q busy=%v %s\nRust=%s\nGo=  %s", cases[i].Text, cases[i].Busy, problem, expect, raw)
			}
		}
	}
	if i != len(cases) {
		t.Fatal("results", i)
	}
	t.Log("cases", i, "sent commands", compared)
}
