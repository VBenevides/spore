package tui

import (
	"bytes"
	"encoding/json"
	"fmt"
	"math/rand"
	"os"
	"os/exec"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func oracleColor(color tcell.Color) string {
	if color == tcell.ColorDefault || color == tcell.ColorReset {
		return "-"
	}
	r, g, b := color.RGB()
	return fmt.Sprintf("%d,%d,%d", r, g, b)
}

func oracleSection(out RenderOutput) map[string]any {
	lines := []any{}
	for _, line := range out.Lines {
		cells := []any{}
		for _, span := range line {
			fg, bg, attributes := span.Style.Decompose()
			mods := []byte("0000")
			for i, mask := range []tcell.AttrMask{tcell.AttrBold, tcell.AttrItalic, 0, tcell.AttrStrikeThrough} {
				if attributes&mask != 0 {
					mods[i] = '1'
				}
			}
			if span.Style != span.Style.Underline(false) {
				mods[2] = '1'
			}
			for _, c := range span.Text {
				color := oracleColor(fg)
				if c == ' ' {
					color = "-"
				}
				cells = append(cells, []any{string(c), color, oracleColor(bg), string(mods)})
			}
		}
		lines = append(lines, cells)
	}
	links, tables, joins := []any{}, []any{}, append([]int{}, out.Joins...)
	for _, l := range out.Links {
		links = append(links, []any{l.Line, l.Column, l.Width, l.Target})
	}
	for _, t := range out.TableRows {
		tables = append(tables, []any{t.Line, t.Cells})
	}
	return map[string]any{"lines": lines, "header": out.HeaderRows, "joins": joins, "links": links, "tables": tables}
}

var oraclePieces = []string{
	"word", " ", "  ", "\n", "\n\n", "界", "é", "🙂", "\t", "a_b", "_", "__", "*", "**", "~~", "<u>", "</u>", "`", "```", "```go\n",
	"[", "]", "(", ")", "](", "https://x.test/a", "src/../a.md", "#", "# ", "> ", "- ", "* ", "|", "| a | b |\n", "|---|:-:|\n",
	"TOOL ", "ERROR ", "SKILL ", "edit ", "bash $ ", " · running", " · failed", "+", "-", "@@", "+3: ", "-3: ", "--- ", "\\", "\r\n", "\x1b[31m", "long-long-long-long-long",
}

func TestSectionsMatchRust(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_SECTIONS_HELPER")
	if helper == "" {
		t.Skip("SPORE_RUST_SECTIONS_HELPER is not set")
	}
	kinds := []string{KindUser, KindAssistant, KindTool, KindError, KindSkill, KindThinking, KindNotice, KindTimer, KindExec, KindCommand, KindJob}
	random := rand.New(rand.NewSource(1))
	var input bytes.Buffer
	var want []string
	var cases []string
	for range 20000 {
		section := Section{Kind: kinds[random.Intn(len(kinds))]}
		var text strings.Builder
		if section.Kind == KindTool && random.Intn(2) == 0 {
			text.WriteString("TOOL edit a.go\n")
		}
		for range random.Intn(60) {
			text.WriteString(oraclePieces[random.Intn(len(oraclePieces))])
		}
		section.Text = text.String()
		if random.Intn(10) == 0 {
			section.Images = []string{"missing/one.png"}
		}
		options := RenderOptions{Width: random.Intn(70), Expanded: random.Intn(2) == 0, Theme: NewTheme(ColorTrueColor, random.Intn(5) == 0), Workspace: "/work"}
		line, err := json.Marshal(map[string]any{"section": section, "width": options.Width, "expanded": options.Expanded, "ascii": options.Theme.ASCII})
		if err != nil {
			t.Fatal(err)
		}
		input.Write(append(line, '\n'))
		got, err := json.Marshal(oracleSection(RenderSection(section, options)))
		if err != nil {
			t.Fatal(err)
		}
		want = append(want, string(got))
		cases = append(cases, string(line))
	}
	command := exec.Command(helper)
	command.Stdin = &input
	output, err := command.Output()
	if err != nil {
		t.Fatal(err)
	}
	rows := strings.Split(strings.TrimSpace(string(output)), "\n")
	if len(rows) != len(want) {
		t.Fatal(len(rows), len(want))
	}
	failures := 0
	for i, row := range rows {
		var value any
		if err := json.Unmarshal([]byte(row), &value); err != nil {
			t.Fatal(err)
		}
		canonical, _ := json.Marshal(value)
		if string(canonical) != want[i] {
			at := 0
			for at < len(canonical) && at < len(want[i]) && canonical[at] == want[i][at] {
				at++
			}
			if failures++; failures <= 4 {
				t.Errorf("case %d %s\nrust %.300s\ngo   %.300s", i, cases[i], canonical[max(0, at-150):], want[i][max(0, at-150):])
			}
		}
	}
	if failures > 0 {
		t.Fatal("differences", failures)
	}
}

func TestWordWrapMatchesRust(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_SECTIONS_HELPER")
	if helper == "" {
		t.Skip("SPORE_RUST_SECTIONS_HELPER is not set")
	}
	pieces := []string{"a", "bb", "cccccccc", " ", "  ", "     ", "界", "é", "e\u0301", "🙂", "👩‍💻", "\u00a0", "\u200b", "-", ".", "\u3000", "█", "|"}
	random := rand.New(rand.NewSource(2))
	var input bytes.Buffer
	var want, cases []string
	for range 100000 {
		var text strings.Builder
		for range random.Intn(30) {
			text.WriteString(pieces[random.Intn(len(pieces))])
		}
		width := 1 + random.Intn(20)
		line, _ := json.Marshal(map[string]any{"wrap": text.String(), "width": width})
		input.Write(append(line, '\n'))
		rows := []string{}
		for _, row := range WordWrapLine(PlainViewLine(text.String(), tcell.StyleDefault), width) {
			rows = append(rows, strings.TrimRight(row.Text(), " "))
		}
		got, _ := json.Marshal(rows)
		want = append(want, string(got))
		cases = append(cases, string(line))
	}
	command := exec.Command(helper)
	command.Stdin = &input
	output, err := command.Output()
	if err != nil {
		t.Fatal(err)
	}
	failures := 0
	for i, row := range strings.Split(strings.TrimSpace(string(output)), "\n") {
		var value []string
		if err := json.Unmarshal([]byte(row), &value); err != nil {
			t.Fatal(err)
		}
		canonical, _ := json.Marshal(value)
		if string(canonical) != want[i] {
			if failures++; failures <= 8 {
				t.Errorf("%s rust %s go %s", cases[i], canonical, want[i])
			}
		}
	}
	if failures > 0 {
		t.Fatal("differences", failures)
	}
}
