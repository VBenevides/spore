package tui

import (
	"context"
	"os"
	"runtime"
	"slices"
	"strings"
	"unicode"
)

// Transcript focus, selection, and copy. The rows of a copy come from the whole
// transcript, so a selection can be longer than the screen.

const clipboardSelectionBytes = 256 * 1024

func copyShortcut(key Key) bool {
	return key.Ctrl() && !key.Alt() && (key.Shift && key.IsChar('c') || key.IsChar('C'))
}

// selectionKey handles the keys of the output pane and of a mouse highlight. It
// reports false for a key that the composer or a panel must still get.
func (a *app) selectionKey(key Key) bool {
	s := a.state
	chat := !a.menuOpen() && s.Question == nil
	if copyShortcut(key) && (a.settings != nil || !s.TranscriptFocused && a.composerSelection() != "" ||
		s.TranscriptSelection == nil && s.Selection == nil) {
		text := a.composerSelection()
		if window := a.settings; window != nil {
			text = ""
			if window.editor != nil {
				text, _ = window.editor.SelectedText()
			} else if window.searching {
				text, _ = window.search.SelectedText()
			}
		}
		if text == "" {
			a.note("Select text before copying.")
		} else {
			a.copySelection(text)
		}
		return true
	}
	if chat && a.outputKey(key) {
		return true
	}
	yank := copyShortcut(key) || !key.Ctrl() && !key.Alt() && (key.IsChar('y') || key.IsChar('Y'))
	// Any other key drops the highlight and then acts as usual.
	if s.TranscriptSelection != nil {
		if yank {
			a.copyTranscript()
		}
		s.TranscriptSelection = nil
		if yank || key.Code == KeyEsc {
			return true
		}
	}
	if s.Selection != nil {
		if yank {
			a.copyScreen(*s.Selection)
		}
		s.Selection = nil
		return yank || key.Code == KeyEsc
	}
	return false
}

func (a *app) composerSelection() string {
	text, _ := a.editor.SelectedText()
	return text
}

// outputKey moves between the composer and the output, and moves the caret.
func (a *app) outputKey(key Key) bool {
	s := a.state
	if key.Ctrl() && key.Alt() && !key.Shift {
		switch {
		case key.Code == KeyUp:
			s.TranscriptFocused = true
			s.MoveTranscriptCaret(0, 0)
			return true
		case key.Code == KeyDown && s.TranscriptFocused:
			s.TranscriptFocused, s.TranscriptSelection = false, nil
			return true
		}
	}
	if !s.TranscriptFocused || key.Ctrl() || key.Alt() {
		return false
	}
	leave := func() bool {
		s.TranscriptFocused, s.TranscriptSelection = false, nil
		return false
	}
	if key.Shift {
		if key.Code == KeyChar {
			return leave()
		}
		return false
	}
	switch {
	case key.Code == KeyLeft || key.IsChar('h'):
		s.MoveTranscriptCaret(-1, 0)
	case key.Code == KeyRight || key.IsChar('l'):
		s.MoveTranscriptCaret(1, 0)
	case key.Code == KeyUp || key.IsChar('k'):
		s.MoveTranscriptCaret(0, -1)
	case key.Code == KeyDown || key.IsChar('j'):
		s.MoveTranscriptCaret(0, 1)
	case key.IsChar('v'):
		if s.TranscriptSelection != nil {
			s.TranscriptSelection = nil
		} else if caret := s.TranscriptCaret; caret != nil {
			s.TranscriptSelection = &TranscriptSelection{*caret, *caret}
		}
	case key.IsChar('y') && s.TranscriptSelection != nil:
		if a.copyTranscript() {
			s.TranscriptSelection = nil
		}
	case key.Code == KeyEsc:
		if s.TranscriptSelection != nil {
			s.TranscriptSelection = nil
		} else {
			s.TranscriptFocused = false
		}
	case key.Code == KeyChar:
		return leave()
	default:
		return false
	}
	return true
}

func orderedSelection(selection TranscriptSelection) (start, end TranscriptPoint) {
	start, end = selection.Start, selection.End
	if end.Row < start.Row || end.Row == start.Row && end.Column < start.Column {
		start, end = end, start
	}
	return start, end
}

func (a *app) copyTranscript() bool {
	text := ""
	if selection := a.state.TranscriptSelection; selection != nil {
		start, end := orderedSelection(*selection)
		if lines, wraps, ok := a.state.ContentRows(start.Row, end.Row); ok {
			width := a.state.TranscriptArea.Width
			rows := make([][]string, len(lines))
			for index, line := range lines {
				rows[index] = lineCells(line, width)
			}
			text = selectionText(rows, CellPoint{start.Column, 0}, CellPoint{end.Column, end.Row - start.Row}, wraps)
		}
	}
	if text == "" {
		a.note("Nothing to copy.")
		return false
	}
	a.copySelection(text)
	return true
}

// lineCells puts one symbol in each cell. The second cell of a wide symbol is
// empty.
func lineCells(line ViewLine, width int) []string {
	cells := make([]string, 0, width)
	for _, cell := range styledCells(line) {
		if cell.width == 0 {
			continue
		}
		if len(cells)+cell.width > width {
			break
		}
		cells = append(cells, cell.symbol)
		for range cell.width - 1 {
			cells = append(cells, "")
		}
	}
	for len(cells) < width {
		cells = append(cells, " ")
	}
	return cells
}

// copyScreen copies a highlight of screen cells, as a panel shows them.
func (a *app) copyScreen(selection ScreenSelection) {
	width, height := a.canvas.Screen.Size()
	rows := make([][]string, height)
	for y := range rows {
		rows[y] = make([]string, width)
		for x := 0; x < width; x++ {
			symbol, _, size := a.canvas.Screen.Get(x, y)
			rows[y][x] = symbol
			x += max(0, size-1)
		}
	}
	text := selectionText(rows, selection.Start, selection.End, Wraps{})
	if text == "" {
		a.note("Nothing to copy.")
		return
	}
	a.copySelection(text)
}

// selectionText reads the selected cells. wraps names the rows that continue on
// the next row, so only explicit line breaks stay.
func selectionText(rows [][]string, start, end CellPoint, wraps Wraps) string {
	if end.Row < start.Row || end.Row == start.Row && end.Column < start.Column {
		start, end = end, start
	}
	var out strings.Builder
	continued := false
	for y := max(0, start.Row); y <= min(end.Row, len(rows)-1); y++ {
		wrap, wrapped := wraps.Lines[y]
		wrapped = wrapped && y < end.Row
		var line string
		if cells := tableAt(wraps, y, end.Row); len(cells) > 1 {
			wrapped = false
			line = tableText(rows, y, start, end, cells)
			y += len(cells) - 1
		} else {
			first, last := 0, len(rows[y])-1
			if y == start.Row {
				first = start.Column
			}
			if y == end.Row {
				last = min(last, end.Column)
			}
			// Cells after the text of a wrapped row are padding, not spaces.
			if wrapped {
				last = min(last, wrap-1)
			}
			line = rowText(rows[y], first, last+1, continued, wrapped)
		}
		if line == "" && out.Len() == 0 {
			continue
		}
		if out.Len() > 0 && !continued {
			out.WriteByte('\n')
		}
		continued = wrapped
		out.WriteString(line)
		if out.Len() > clipboardSelectionBytes {
			break
		}
	}
	return strings.TrimRightFunc(out.String(), unicode.IsSpace)
}

func cellText(row []string, from, to int) string {
	from, to = max(0, from), min(len(row), to)
	if from >= to {
		return ""
	}
	return strings.Join(row[from:to], "")
}

// rowText reads the cells first..end of one row without the block gutter and
// the borders. The gutter is the rail and one space in the first two cells, so
// the same characters further right, such as a table border, stay.
func rowText(row []string, first, end int, continued, wrapped bool) string {
	line := cellText(row, first, end)
	// A space at a wrap point belongs to the text.
	if !wrapped {
		line = strings.TrimRightFunc(line, unicode.IsSpace)
	}
	rails := []string{"▎", "|", "█"}
	switch {
	case first == 0:
		// A blank block row is only the rail.
		if slices.Contains(rails, line) {
			return ""
		}
		// Code blocks have leading spaces, so keep the other cell offsets.
		for _, rail := range rails {
			if rest, found := strings.CutPrefix(line, rail+" "); found {
				line = rest
				break
			}
		}
	case first == 1 && len(row) > 0 && slices.Contains(rails, row[0]):
		line = strings.TrimPrefix(line, " ")
	}
	if !continued {
		line = strings.TrimLeft(line, "│")
	}
	if !wrapped {
		line = strings.TrimRight(line, "│")
	}
	return line
}

// tableAt returns the selected rows of a wrapped table row that holds y.
func tableAt(wraps Wraps, y, last int) [][][2]int {
	top := -1
	for row := range wraps.Tables {
		if row <= y && row > top {
			top = row
		}
	}
	if top < 0 {
		return nil
	}
	cells := wraps.Tables[top]
	cells = cells[min(y-top, len(cells)):]
	return cells[:min(len(cells), last-y+1)]
}

// tableText joins the wrapped parts of each cell of one table row.
func tableText(rows [][]string, top int, start, end CellPoint, table [][][2]int) string {
	texts := make([]string, len(table[0]))
	for offset, row := range table {
		y := top + offset
		if y >= len(rows) {
			break
		}
		first, last := 0, len(rows[y])-1
		if y == start.Row {
			first = start.Column
		}
		if y == end.Row {
			last = min(last, end.Column)
		}
		for index := range min(len(texts), len(row)) {
			x, width := row[index][0], row[index][1]
			texts[index] += cellText(rows[y], max(x, first), min(x+width, last+1))
		}
	}
	for index := range texts {
		texts[index] = strings.TrimSpace(texts[index])
	}
	// The borders stand two columns outside the first and last cell.
	left, final := max(0, table[0][0][0]-2), table[0][len(table[0])-1][0]
	whole := (top > start.Row || start.Column <= left) && (top+len(table)-1 < end.Row || end.Column > final)
	if whole {
		return "| " + strings.Join(texts, " | ") + " |"
	}
	return strings.Join(slices.DeleteFunc(texts, func(text string) bool { return text == "" }), " | ")
}

// copySelection copies terminal text. It tries the desktop, then tmux, then the
// terminal.
func (a *app) copySelection(text string) {
	if len(text) > clipboardSelectionBytes || strings.ContainsFunc(text, func(c rune) bool {
		return unicode.IsControl(c) && c != '\n' && c != '\r' && c != '\t'
	}) {
		a.note("Invalid selection text.")
		return
	}
	programs := [][]string{{"wl-copy"}, {"xclip", "-selection", "clipboard"}, {"xsel", "--clipboard", "--input"}}
	if runtime.GOOS == "darwin" {
		programs = [][]string{{"pbcopy"}}
	}
	// An explicit copy can ask tmux to write the clipboard, because its default
	// policy ignores the OSC 52 request of an application.
	if os.Getenv("TMUX") != "" {
		programs = append(programs, []string{"tmux", "load-buffer", "-w", "-b", "spore-clipboard", "-"})
	}
	run := a.desktop
	a.later(func() func() {
		ctx, cancel := context.WithTimeout(context.Background(), clipboardTimeout)
		defer cancel()
		for _, program := range programs {
			if run(ctx, text, program[0], program[1:]...) == nil {
				return func() { a.note("Copied to clipboard.") }
			}
		}
		return func() {
			a.canvas.Screen.SetClipboard([]byte(text))
			a.note("Clipboard request sent; the terminal must allow OSC 52 writes.")
		}
	})
}

// paintSelection highlights the selected transcript cells and the caret.
func (a *app) paintSelection(theme Theme) {
	s := a.state
	area := s.TranscriptArea
	if area == nil {
		return
	}
	paint := func(row, from, to int) {
		cell, ok := s.TranscriptScreen(TranscriptPoint{from, row})
		if !ok {
			return
		}
		for x := cell.Column; x <= min(area.X+to, area.X+area.Width-1); x++ {
			a.restyle(x, cell.Row, theme)
		}
	}
	if selection := s.TranscriptSelection; selection != nil {
		start, end := orderedSelection(*selection)
		first := max(start.Row, s.TranscriptViewRows)
		for row := first; row <= min(end.Row, s.TranscriptViewRows+area.Height-1); row++ {
			// Later rows run from the left edge, as in a text editor.
			from, to := 0, area.Width-1
			if row == start.Row {
				from = start.Column
			}
			if row == end.Row {
				to = end.Column
			}
			paint(row, from, to)
		}
	}
	if s.TranscriptFocused && s.TranscriptCaret != nil {
		paint(s.TranscriptCaret.Row, s.TranscriptCaret.Column, s.TranscriptCaret.Column)
	}
}

// paintScreenSelection highlights a selection of screen cells over a panel.
func (a *app) paintScreenSelection(theme Theme) {
	selection := a.state.Selection
	if selection == nil {
		return
	}
	start, end := selection.Start, selection.End
	if end.Row < start.Row || end.Row == start.Row && end.Column < start.Column {
		start, end = end, start
	}
	width, height := a.canvas.Screen.Size()
	for y := max(0, start.Row); y <= min(end.Row, height-1); y++ {
		from, to := 0, width-1
		if y == start.Row {
			from = start.Column
		}
		if y == end.Row {
			to = min(to, end.Column)
		}
		for x := from; x <= to; x++ {
			a.restyle(x, y, theme)
		}
	}
}

func (a *app) restyle(x, y int, theme Theme) {
	text, _, width := a.canvas.Screen.Get(x, y)
	if width > 0 {
		a.canvas.Screen.Put(x, y, text, theme.Selection())
	}
}
