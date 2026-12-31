package tui

import (
	"strings"

	"github.com/gdamore/tcell/v2"
	"github.com/rivo/uniseg"
)

// ViewSpan is one styled run of terminal cells.
type ViewSpan struct {
	Text  string
	Style tcell.Style
}

// ViewLine is a row of styled spans, corresponding to one rendered line.
type ViewLine []ViewSpan

func PlainViewLine(text string, style tcell.Style) ViewLine {
	return ViewLine{{text, style}}
}

func (line ViewLine) Text() string {
	var out strings.Builder
	for _, span := range line {
		out.WriteString(span.Text)
	}
	return out.String()
}

func ViewLineWidth(line ViewLine) int {
	width := 0
	for _, span := range line {
		width += DisplayWidth(span.Text)
	}
	return width
}

// DrawViewLine clips one styled row to the area. It never draws half a glyph.
func (c Canvas) DrawViewLine(area Rect, row int, line ViewLine) {
	if area.Width <= 0 || area.Height <= 0 || row < 0 || row >= area.Height {
		return
	}
	x := area.X
	right := area.X + area.Width
	y := area.Y + row
	for _, span := range line {
		if x >= right {
			return
		}
		room := right - x
		display := ClipLine(span.Text, room)
		if display != "" {
			c.Line(Rect{X: x, Y: y, Width: room, Height: 1}, display, span.Style)
			x += DisplayWidth(display)
		}
	}
}

func (c Canvas) DrawViewLines(area Rect, lines []ViewLine) {
	for row, line := range lines {
		if row >= area.Height {
			return
		}
		c.DrawViewLine(area, row, line)
	}
}

func runeCellWidth(character rune) int {
	if character == '\t' {
		return 0
	}
	return uniseg.StringWidth(string(character))
}

func expandTabs(text string) string {
	var expanded strings.Builder
	column := 0
	for _, character := range text {
		if character == '\t' {
			spaces := 4 - column%4
			expanded.WriteString(strings.Repeat(" ", spaces))
			column += spaces
		} else {
			expanded.WriteRune(character)
			column += runeCellWidth(character)
		}
	}
	return expanded.String()
}

func splitInclusiveSpace(line string) []string {
	var chunks []string
	var current strings.Builder
	for _, character := range line {
		current.WriteRune(character)
		if character == ' ' {
			chunks = append(chunks, current.String())
			current.Reset()
		}
	}
	if current.Len() > 0 {
		chunks = append(chunks, current.String())
	}
	return chunks
}

func wrapLogicalLine(line string, width int, rows *[]string) {
	var current strings.Builder
	used := 0
	for _, chunk := range splitInclusiveSpace(line) {
		chunkWidth := DisplayWidth(chunk)
		if chunkWidth <= width-used {
			current.WriteString(chunk)
			used += chunkWidth
			continue
		}
		if used > 0 {
			*rows = append(*rows, current.String())
			current.Reset()
			used = 0
		}
		if chunkWidth <= width {
			current.WriteString(chunk)
			used = chunkWidth
			continue
		}
		graphemes := newGraphemes(chunk)
		for graphemes.Next() {
			symbol := graphemes.Str()
			cells := DisplayWidth(symbol)
			if used+cells > width && current.Len() > 0 {
				*rows = append(*rows, current.String())
				current.Reset()
				used = 0
			}
			current.WriteString(symbol)
			used += cells
		}
	}
	*rows = append(*rows, current.String())
}

// WrapDisplayLines wraps composer-style text to display columns. It expands
// tabs, wraps at spaces, and hard-splits a word wider than the width.
func WrapDisplayLines(text string, width int) []string {
	if width < 1 {
		width = 1
	}
	var rows []string
	for _, line := range strings.Split(text, "\n") {
		wrapLogicalLine(expandTabs(line), width, &rows)
	}
	return rows
}
