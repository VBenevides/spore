package tui

import (
	"slices"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func TestTablesStopAtTheColumnCap(t *testing.T) {
	row := func(n int) string { return "|" + strings.Repeat("x|", n) }
	if len(tableCells(row(maxTableColumns))) != maxTableColumns || tableCells(row(maxTableColumns+1)) != nil {
		t.Fatal("column cap")
	}
	for _, line := range []string{"", "|", "|a|", "a|b|", "|a|b"} {
		if tableCells(line) != nil {
			t.Fatal(line)
		}
	}
}

func TestShrinkWidthsKeepsWideColumnsFair(t *testing.T) {
	for _, item := range []struct {
		widths    []int
		available int
		want      []int
	}{
		{[]int{10, 9}, 10, []int{5, 5}},
		{[]int{100, 1}, 50, []int{49, 1}},
		{[]int{3, 2}, 1, []int{3, 2}},
		{nil, 1, nil},
	} {
		widths := slices.Clone(item.widths)
		shrinkWidths(widths, item.available)
		if !slices.Equal(widths, item.want) {
			t.Fatal(item, widths)
		}
	}
}

func TestInlineDelimiters(t *testing.T) {
	theme := NewTheme(ColorTrueColor, false)
	line := inlineLine(strings.Repeat("[", 64), tcell.StyleDefault, theme)
	if len(line) != 64 {
		t.Fatal(len(line))
	}
	line = inlineLine("plain **bold** *italic* `code` [label](https://example.test/a)", tcell.StyleDefault, theme)
	if line.Text() != "plain bold italic code label (https://example.test/a)" {
		t.Fatal(line.Text())
	}
	deep := strings.Repeat("**a ", 40)
	if got := inlineLine(deep, tcell.StyleDefault, theme).Text(); !strings.Contains(got, "a") {
		t.Fatal(got)
	}
}

func TestTokenDiffBoundsLargeInput(t *testing.T) {
	old := strings.Repeat("a ", 150) + "old " + strings.Repeat("b ", 150)
	parts := tokenDiff(old, strings.Replace(old, "old", "new", 1))
	var changed []string
	for _, part := range parts {
		if part.op != diffSame {
			changed = append(changed, part.text)
		}
	}
	if !slices.Equal(changed, []string{"old", "new"}) {
		t.Fatal(changed)
	}
}

func TestRenderSectionFoldsAndStripsControls(t *testing.T) {
	section := Section{Kind: KindTool, Text: "TOOL bash $ ls · completed\n\x1b[2Ja\nb\nc\nd\ne\nf"}
	options := RenderOptions{Width: 60, Theme: NewTheme(ColorNone, false)}
	out := RenderSection(section, options)
	var rows []string
	for _, line := range out.Lines {
		rows = append(rows, line.Text())
	}
	want := []string{"| $ ls", "| [2Ja", "| b", "| c", "| d", "| ... (2 more lines, ctrl+o to expand)", ""}
	if !slices.Equal(rows, want) || out.HeaderRows != 1 {
		t.Fatal(rows, out.HeaderRows)
	}
	options.Expanded = true
	if len(RenderSection(section, options).Lines) != 8 {
		t.Fatal("expanded rows")
	}
}
