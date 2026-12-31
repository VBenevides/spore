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
	"testing"
	"time"
	"unicode/utf8"
)

func TestComposerRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_COMPOSER_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_COMPOSER_HELPER for local Rust composer oracle")
	}
	type view struct {
		Rows    []string `json:"rows"`
		Caret   Caret    `json:"caret"`
		Home    int      `json:"home"`
		End     int      `json:"end"`
		Pointer int      `json:"pointer"`
	}
	type fixture struct {
		Text   string `json:"text"`
		Width  int    `json:"width"`
		Cursor int    `json:"cursor"`
		Row    int    `json:"row"`
		Column int    `json:"column"`
	}
	rng := rand.New(rand.NewPCG(256, 64))
	tokens := []string{"é", "界", "é", "👩‍💻", "❤️", "abc", "\t", "\n", " ", "_words.", "\x1b", "\u202e", "कवि"}
	widths := []int{0, 1, 2, 8, 116}
	cases := make([]fixture, 1000)
	expected := make([]view, len(cases))
	var input bytes.Buffer
	for i := range cases {
		v := fixture{Width: widths[rng.IntN(len(widths))], Row: rng.IntN(20), Column: rng.IntN(120)}
		for range rng.IntN(64) {
			v.Text += tokens[rng.IntN(len(tokens))]
		}
		v.Cursor = rng.IntN(utf8.RuneCountInString(v.Text) + 1)
		cases[i] = v
		var e Editor
		typeEditor(&e, v.Text)
		e.MoveTo(v.Cursor, false)
		e.HomeVisual(v.Width, false)
		home := e.Cursor()
		e.MoveTo(v.Cursor, false)
		e.EndVisual(v.Width, false)
		end := e.Cursor()
		e.PlaceCaret(v.Row, v.Column, v.Width)
		expected[i] = view{WrapComposer(v.Text, v.Width), CaretPosition(v.Text, v.Width), home, end, e.Cursor()}
		raw, err := json.Marshal(v)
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
	scanner.Buffer(make([]byte, 4096), 1<<20)
	i := 0
	for scanner.Scan() {
		if i >= len(cases) {
			t.Fatal("extra oracle output")
		}
		var got view
		if err := json.Unmarshal(scanner.Bytes(), &got); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(got, expected[i]) {
			t.Fatalf("case %d %+v\nRust=%+v\nGo=%+v", i, cases[i], got, expected[i])
		}
		i++
	}
	if scanner.Err() != nil || i != len(cases) {
		t.Fatal(i, scanner.Err())
	}
}
