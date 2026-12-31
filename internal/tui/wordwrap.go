package tui

import (
	"strings"
	"unicode"

	"github.com/gdamore/tcell/v2"
)

type styledCell struct {
	symbol string
	width  int
	style  tcell.Style
}

func (c styledCell) whitespace() bool {
	if c.symbol == "\u200b" {
		return true
	}
	return c.symbol != "\u00a0" && strings.TrimFunc(c.symbol, unicode.IsSpace) == ""
}

func printableASCII(text string) bool {
	for i := range len(text) {
		if text[i] < 0x20 || text[i] > 0x7e {
			return false
		}
	}
	return true
}

// styledCells splits each span into graphemes and drops control characters.
func styledCells(line ViewLine) []styledCell {
	size := 0
	for _, span := range line {
		size += len(span.Text)
	}
	cells := make([]styledCell, 0, size)
	for _, span := range line {
		// Each byte of printable ASCII is one cell, so no segmentation is needed.
		if printableASCII(span.Text) {
			for i := range len(span.Text) {
				cells = append(cells, styledCell{span.Text[i : i+1], 1, span.Style})
			}
			continue
		}
		graphemes := newGraphemes(span.Text)
		for graphemes.Next() {
			symbol := graphemes.Str()
			if strings.IndexFunc(symbol, unicode.IsControl) < 0 {
				cells = append(cells, styledCell{symbol, graphemes.Width(), span.Style})
			}
		}
	}
	return cells
}

func joinCells(cells []styledCell) ViewLine {
	var line ViewLine
	var text strings.Builder
	for i, cell := range cells {
		text.WriteString(cell.symbol)
		if i+1 == len(cells) || cells[i+1].style != cell.style {
			line = append(line, ViewSpan{text.String(), cell.style})
			text.Reset()
		}
	}
	return line
}

// WordWrapLine wraps one styled line at word boundaries and keeps leading
// spaces. It follows the ratatui word wrapper, so page geometry is unchanged.
func WordWrapLine(line ViewLine, width int) []ViewLine {
	width = max(1, width)
	var wrapped []ViewLine
	var pending, word, spaces []styledCell
	lineWidth, wordWidth, spaceWidth := 0, 0, 0
	nonSpacePrevious := false
	for _, cell := range styledCells(line) {
		space := cell.whitespace()
		if cell.width > width {
			continue
		}
		if nonSpacePrevious && space || len(pending) == 0 && wordWidth+spaceWidth+cell.width > width {
			pending = append(append(pending, spaces...), word...)
			lineWidth += spaceWidth + wordWidth
			spaces, word = spaces[:0], word[:0]
			spaceWidth, wordWidth = 0, 0
		}
		if lineWidth >= width || cell.width > 0 && lineWidth+spaceWidth+wordWidth >= width {
			remaining := max(0, width-lineWidth)
			wrapped = append(wrapped, joinCells(pending))
			pending = pending[:0]
			lineWidth = 0
			// Remove spaces up to the end of the finished row.
			for len(spaces) > 0 && spaces[0].width <= remaining {
				spaceWidth -= spaces[0].width
				remaining -= spaces[0].width
				spaces = spaces[1:]
			}
			if space && len(spaces) == 0 {
				continue
			}
		}
		if space {
			spaceWidth += cell.width
			spaces = append(spaces, cell)
		} else {
			wordWidth += cell.width
			word = append(word, cell)
		}
		nonSpacePrevious = !space
	}
	pending = append(append(pending, spaces...), word...)
	if len(pending) > 0 || len(wrapped) == 0 {
		wrapped = append(wrapped, joinCells(pending))
	}
	return wrapped
}

// wrappedStarts gives the first visual row of each line and the row total.
func wrappedStarts(lines []ViewLine, width int) ([]int, int) {
	starts := make([]int, len(lines))
	total := 0
	for i, line := range lines {
		starts[i] = total
		total += len(WordWrapLine(line, width))
	}
	return starts, total
}
