package tui

import (
	"strconv"
	"strings"

	"github.com/gdamore/tcell/v2"
)

// composerGutterWidth gives each logical line one number across wrapped rows.
func composerGutterWidth(input string, width int, enabled bool) int {
	if !enabled {
		return 0
	}
	gutter := len(strconv.Itoa(strings.Count(input, "\n")+1)) + 1
	if width > gutter+1 {
		return gutter
	}
	return 0
}

// paneBorder draws a box and returns the area inside it. A pane too small for
// a box stays unframed.
func paneBorder(canvas Canvas, outer Rect, focused bool, theme Theme) Rect {
	if outer.Width < 3 || outer.Height < 3 {
		return outer
	}
	style := theme.Style(TokenMuted)
	if focused {
		style = theme.Accent()
	}
	glyphs := []string{"╭", "╮", "╰", "╯", "│", "─"}
	if theme.ASCII {
		glyphs = []string{"+", "+", "+", "+", "|", "-"}
	}
	return drawBox(canvas, outer, glyphs, style)
}

// drawBox draws a border from the corner, side, and edge glyphs.
func drawBox(canvas Canvas, outer Rect, glyphs []string, style tcell.Style) Rect {
	put := func(x, y, glyph int) {
		canvas.patch(x, y, glyphs[glyph], style)
	}
	right, bottom := outer.X+outer.Width-1, outer.Y+outer.Height-1
	for x := outer.X + 1; x < right; x++ {
		put(x, outer.Y, 5)
		put(x, bottom, 5)
	}
	for y := outer.Y + 1; y < bottom; y++ {
		put(outer.X, y, 4)
		put(right, y, 4)
	}
	put(outer.X, outer.Y, 0)
	put(right, outer.Y, 1)
	put(outer.X, bottom, 2)
	put(right, bottom, 3)
	return Rect{outer.X + 1, outer.Y + 1, max(0, outer.Width-2), max(0, outer.Height-2)}
}

// composerSelection includes the character under the caret in Vim visual mode.
func composerSelection(editor *Editor, vim *Vim) (start, end int, ok bool) {
	if vim != nil && vim.Mode() == VimVisual {
		if !editor.anchored {
			return 0, 0, false
		}
		return min(editor.anchor, editor.cursor), min(max(editor.anchor, editor.cursor)+1, len(editor.buffer)), true
	}
	return editor.Selection()
}

// selectionColumns returns the selected columns of one wrapped row.
func selectionColumns(row int, start, end Caret, width int) (int, int) {
	from, to := 0, width
	if row == start.Row {
		from = start.Column
	}
	if row == end.Row {
		to = end.Column
		// A wrap point owns no cell on the next row.
		if end.Column == 0 && row > start.Row {
			to = 0
		}
	}
	return from, to
}

func (c Canvas) restyle(x, y int, theme Theme) {
	if x < 0 || y < 0 {
		return
	}
	if bounds := c.Bounds(); x >= bounds.Width || y >= bounds.Height {
		return
	}
	text, _, _ := c.Screen.Get(x, y)
	c.Screen.Put(x, y, text, theme.Selection())
}

// DrawComposer paints the input box. A nil vim means Vim mode is off. The
// caret shows only when no approval owns the keys.
func (s *ClientState) DrawComposer(canvas Canvas, editor *Editor, vim *Vim, composer Rect, theme Theme) {
	canvas.Clear(composer, theme.Surface())
	area := paneBorder(canvas, composer, !s.TranscriptFocused, theme)
	if vim != nil && composer.Width > 14 && composer.Height >= 3 {
		label := " " + vim.Mode().Label() + " "
		if command, ok := vim.CommandLine(); ok {
			label = " :" + Sanitize(command) + " "
		}
		canvas.drawPatched(composer.X+2, composer.Y, composer.Width-4, PlainViewLine(label, theme.Accent()))
	}
	input := Sanitize(editor.Text())
	gutter := composerGutterWidth(input, area.Width, s.Preferences.ComposerLineNumbers)
	gutterX := area.X
	s.ComposerGutter = gutter
	area.X += gutter
	area.Width = max(0, area.Width-gutter)
	overflow := len(editor.WrappedInput(max(1, area.Width)).Rows) > area.Height
	track := overflow && area.Width > 1 && area.Height > 0
	if track {
		area.Width--
	}
	width := max(1, area.Width)
	layout := editor.WrappedInput(width)
	rows := layout.Rows
	maxScroll := max(0, len(rows)-area.Height)
	s.ComposerMaxScroll = maxScroll
	caret := editor.WrappedCaret(width)
	scroll := max(0, caret.Row-max(0, area.Height-1))
	if s.ComposerManualScroll != nil {
		scroll = *s.ComposerManualScroll
	}
	scroll = max(0, min(scroll, maxScroll))
	if track {
		height := area.Height
		thumb := min(max(height*height/max(1, len(rows)), 1), height)
		top := scroll * (height - thumb) / max(1, maxScroll)
		for row := range height {
			symbol := "│"
			if theme.ASCII {
				symbol = "|"
			}
			if row >= top && row < top+thumb {
				symbol = "█"
				if theme.ASCII {
					symbol = "#"
				}
			}
			canvas.drawPatched(area.X+area.Width, area.Y+row, 1, PlainViewLine(symbol, theme.Style(TokenMuted)))
		}
	}
	if gutter > 0 {
		for index, row := range layout.LogicalStarts {
			if row < scroll || row >= scroll+area.Height {
				continue
			}
			number := strconv.Itoa(index + 1)
			number = strings.Repeat(" ", max(0, gutter-1-len(number))) + number + " "
			canvas.drawPatched(gutterX, area.Y+row-scroll, gutter, PlainViewLine(number, theme.Style(TokenGrey)))
		}
	}
	box := area
	s.ComposerArea = &box
	s.ComposerScroll = scroll
	for row := scroll; row < len(rows) && row < scroll+area.Height; row++ {
		canvas.drawPatched(area.X, area.Y+row-scroll, area.Width, PlainViewLine(rows[row], theme.Surface()))
	}
	if start, end, ok := composerSelection(editor, vim); ok {
		characters := []rune(input)
		from := CaretPosition(string(characters[:min(start, len(characters))]), width)
		to := CaretPosition(string(characters[:min(end, len(characters))]), width)
		for row := max(from.Row, scroll); row <= to.Row && row-scroll < area.Height; row++ {
			first, last := selectionColumns(row, from, to, width)
			for column := first; column < min(last, area.Width); column++ {
				canvas.restyle(area.X+column, area.Y+row-scroll, theme)
			}
		}
	}
	if area.Width > 0 && area.Height > 0 && s.Approval == nil && caret.Row >= scroll && caret.Row < scroll+area.Height {
		canvas.Screen.ShowCursor(area.X+caret.Column, area.Y+caret.Row-scroll)
	} else {
		canvas.Screen.HideCursor()
	}
}
