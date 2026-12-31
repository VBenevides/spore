package tui

import (
	"math"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/gdamore/tcell/v2"
)

// maxTableColumns bounds the grid format. Wider rows stay literal text.
const maxTableColumns = 32

func isAlphanumeric(c rune) bool {
	return unicode.IsLetter(c) || unicode.IsNumber(c) || unicode.Is(unicode.Other_Alphabetic, c)
}

// findUnderscore finds an underscore delimiter that is not inside a word.
func findUnderscore(text, delimiter string, open bool) int {
	for start := 0; ; {
		offset := strings.Index(text[start:], delimiter)
		if offset < 0 {
			return -1
		}
		index := start + offset
		before, _ := utf8.DecodeLastRuneInString(text[:index])
		after, hasAfter := firstRune(text[index+len(delimiter):])
		if open && !isAlphanumeric(before) && hasAfter && !unicode.IsSpace(after) {
			return index
		}
		if !open && index > 0 && !unicode.IsSpace(before) && !isAlphanumeric(after) {
			return index
		}
		start = index + len(delimiter)
	}
}

func firstRune(text string) (rune, bool) {
	for _, c := range text {
		return c, true
	}
	return 0, false
}

// inlineDelimiters is in precedence order.
var inlineDelimiters = [8]string{"**", "__", "~~", "<u>", "`", "*", "_", "["}

// nextDelimiter finds the earliest delimiter. A delimiter that is absent from a
// suffix stays absent from later suffixes, so one miss is enough.
func nextDelimiter(rest string, absent *[8]bool) (int, int) {
	found, slot := -1, -1
	for i, delimiter := range inlineDelimiters {
		if absent[i] {
			continue
		}
		var index int
		if delimiter == "__" || delimiter == "_" {
			index = findUnderscore(rest, delimiter, true)
		} else {
			index = strings.Index(rest, delimiter)
		}
		if index < 0 {
			absent[i] = true
			continue
		}
		if found < 0 || index < found || index == found && len(delimiter) > len(inlineDelimiters[slot]) {
			found, slot = index, i
		}
	}
	return found, slot
}

// closingDelimiter returns the close offset, the closing text length, and the
// link target length.
func closingDelimiter(delimiter, after string) (end, closer, urlEnd int, ok bool) {
	switch delimiter {
	case "__", "_":
		end = findUnderscore(after, delimiter, false)
		return end, len(delimiter), 0, end >= 0
	case "<u>":
		end = strings.Index(after, "</u>")
		return end, 4, 0, end >= 0
	case "[":
		end, urlEnd, ok = linkBounds(after)
		return end, 1, urlEnd, ok
	}
	end = strings.Index(after, delimiter)
	return end, len(delimiter), 0, end >= 0
}

type inlineContext struct {
	theme     Theme
	code      tcell.Style
	workspace string
	links     []InlineLink
}

// addEmphasis adds the bold and italic of a line style to every span.
func addEmphasis(line ViewLine, base tcell.Style) {
	_, _, attributes := base.Decompose()
	for i := range line {
		if attributes&tcell.AttrBold != 0 {
			line[i].Style = line[i].Style.Bold(true)
		}
		if attributes&tcell.AttrItalic != 0 {
			line[i].Style = line[i].Style.Italic(true)
		}
	}
}

// line renders inline Markdown.
func (context *inlineContext) line(text string, base tcell.Style, depth int) ViewLine {
	if depth >= 16 {
		return PlainViewLine(text, base)
	}
	var spans ViewLine
	rest := text
	var absent, unclosed [8]bool
	for rest != "" {
		index, slot := nextDelimiter(rest, &absent)
		if index < 0 {
			spans = append(spans, ViewSpan{rest, base})
			break
		}
		if index > 0 {
			spans = append(spans, ViewSpan{rest[:index], base})
		}
		delimiter := inlineDelimiters[slot]
		after := rest[index+len(delimiter):]
		var end, closer, urlEnd int
		ok := false
		if !unclosed[slot] {
			end, closer, urlEnd, ok = closingDelimiter(delimiter, after)
		}
		if !ok {
			unclosed[slot] = true
			spans = append(spans, ViewSpan{delimiter, base})
			rest = after
			continue
		}
		inside := after[:end]
		switch delimiter {
		case "`":
			spans = append(spans, ViewSpan{inside, context.code})
		case "**", "__":
			spans = append(spans, context.line(inside, base.Bold(true), depth+1)...)
		case "*", "_":
			spans = append(spans, ViewSpan{inside, base.Italic(true)})
		case "~~":
			spans = append(spans, ViewSpan{inside, base.StrikeThrough(true)})
		case "<u>":
			spans = append(spans, ViewSpan{inside, base.Underline(true)})
		case "[":
			url := linkDestination(after[end+2:end+2+urlEnd], context.workspace)
			label := context.line(inside, base, depth+1)
			visible := label.Text() + " (" + url + ")"
			for i := range label {
				label[i].Style = label[i].Style.Foreground(context.theme.Color(TokenCyan)).Underline(true)
			}
			spans = append(spans, label...)
			spans = append(spans, ViewSpan{" (" + url + ")", context.theme.Style(TokenMuted)})
			if url != "" {
				context.links = append(context.links, InlineLink{visible, url})
			}
			rest = after[end+2+urlEnd+1:]
			continue
		}
		rest = after[end+closer:]
	}
	return spans
}

func inlineLine(text string, base tcell.Style, theme Theme) ViewLine {
	context := inlineContext{theme: theme, code: theme.Style(TokenMint)}
	return context.line(text, base, 0)
}

func cellSum(text string) int {
	width := 0
	for _, c := range text {
		width += runeCellWidth(c)
	}
	return width
}

func cellSumLine(line ViewLine) int {
	width := 0
	for _, span := range line {
		width += cellSum(span.Text)
	}
	return width
}

// wrapCells wraps by character, not by word.
func wrapCells(line ViewLine, width int) []ViewLine {
	width = max(1, width)
	var out []ViewLine
	var spans ViewLine
	used := 0
	for _, span := range line {
		start := 0
		for index, c := range span.Text {
			cells := runeCellWidth(c)
			if used > 0 && used+cells > width {
				if index > start {
					spans = append(spans, ViewSpan{span.Text[start:index], span.Style})
				}
				start = index
				out = append(out, spans)
				spans = nil
				used = 0
			}
			used += cells
		}
		if start < len(span.Text) {
			spans = append(spans, ViewSpan{span.Text[start:], span.Style})
		}
	}
	if len(spans) > 0 || len(out) == 0 {
		out = append(out, spans)
	}
	return out
}

type tableLayout struct {
	widths            []int
	header, separator bool
}

func tableCells(line string) []string {
	inner, ok := strings.CutPrefix(strings.TrimSpace(line), "|")
	if !ok {
		return nil
	}
	if inner, ok = strings.CutSuffix(inner, "|"); !ok {
		return nil
	}
	cells := strings.SplitN(inner, "|", maxTableColumns+2)
	if len(cells) < 2 || len(cells) > maxTableColumns {
		return nil
	}
	for i := range cells {
		cells[i] = strings.TrimSpace(cells[i])
	}
	return cells
}

func tableSeparator(cells []string) bool {
	for _, cell := range cells {
		value := strings.Trim(cell, ":")
		if value == "" || strings.Trim(value, "-") != "" {
			return false
		}
	}
	return true
}

// tableLayouts gives a layout to each line of a table outside code fences.
func tableLayouts(lines []string, theme Theme, contentWidth int) []*tableLayout {
	layouts := make([]*tableLayout, len(lines))
	code := false
	for index := 0; index < len(lines); {
		if strings.HasPrefix(strings.TrimLeftFunc(lines[index], unicode.IsSpace), "```") {
			code = !code
			index++
			continue
		}
		if code || tableCells(lines[index]) == nil {
			index++
			continue
		}
		start := index
		var rows [][]string
		separated := false
		for ; index < len(lines); index++ {
			cells := tableCells(lines[index])
			if cells == nil {
				break
			}
			rows = append(rows, cells)
			separated = separated || tableSeparator(cells)
		}
		if !separated {
			continue
		}
		var widths []int
		for _, cells := range rows {
			for column, cell := range cells {
				if column == len(widths) {
					widths = append(widths, 0)
				}
				widths[column] = max(widths[column], cellSumLine(inlineLine(cell, theme.Style(TokenTextBright), theme)))
			}
		}
		minimum := len(widths) * 3
		shrinkWidths(widths, max(minimum, contentWidth-minimum-1))
		for offset, cells := range rows {
			layouts[start+offset] = &tableLayout{widths, offset == 0, tableSeparator(cells)}
		}
	}
	return layouts
}

// shrinkWidths takes cells from the widest columns in one level pass.
func shrinkWidths(widths []int, available int) {
	maximum, sum := 0, 0
	for _, width := range widths {
		maximum, sum = max(maximum, width), sum+width
	}
	if maximum <= 3 || sum <= available {
		return
	}
	target := max(available, len(widths)*3)
	low, high := 3, maximum
	for low < high {
		middle := (low + high + 1) / 2
		total := 0
		for _, width := range widths {
			total += min(width, middle)
		}
		if total <= target {
			low = middle
		} else {
			high = middle - 1
		}
	}
	total := 0
	for _, width := range widths {
		total += min(width, low)
	}
	remaining := max(0, target-total)
	for i, width := range widths {
		widths[i] = min(width, low)
		if remaining > 0 && width > low {
			widths[i]++
			remaining--
		}
	}
}

func cellDivider(last bool) string {
	if last {
		return " |"
	}
	return " | "
}

// tableRows formats one source row. cells gives the column and width of the
// text in each cell for each output line.
func tableRows(source []string, layout *tableLayout, theme Theme) (lines []ViewLine, cells [][][2]int) {
	muted := theme.Style(TokenMuted)
	if layout.separator {
		line := ViewLine{{"| ", muted}}
		for column, width := range layout.widths {
			line = append(line, ViewSpan{strings.Repeat("-", width), muted},
				ViewSpan{cellDivider(column+1 == len(layout.widths)), muted})
		}
		return []ViewLine{line}, nil
	}
	bright := theme.Style(TokenTextBright)
	if layout.header {
		bright = bright.Bold(true)
	}
	wrapped := make([][]ViewLine, len(layout.widths))
	height := 1
	for column, width := range layout.widths {
		cell := ""
		if column < len(source) {
			cell = source[column]
		}
		wrapped[column] = wrapCells(inlineLine(cell, bright, theme), width)
		height = max(height, len(wrapped[column]))
	}
	for row := range height {
		line := ViewLine{{"| ", muted}}
		var positions [][2]int
		x := 4 // The gutter and the opening "| " take two columns each.
		for column, width := range layout.widths {
			visible := 0
			if row < len(wrapped[column]) {
				visible = cellSumLine(wrapped[column][row])
				line = append(line, wrapped[column][row]...)
			}
			positions = append(positions, [2]int{x, visible})
			x += width + 3
			if visible < width {
				line = append(line, ViewSpan{strings.Repeat(" ", width-visible), theme.Style(TokenTextBright)})
			}
			line = append(line, ViewSpan{cellDivider(column+1 == len(layout.widths)), muted})
		}
		lines = append(lines, line)
		cells = append(cells, positions)
	}
	return lines, cells
}

// clipToColumns cuts a line to the columns that the rows can hold.
func clipToColumns(line string, width, rows int) (string, int, bool) {
	limit := math.MaxInt
	if rows <= math.MaxInt/width {
		limit = width * rows
	}
	columns := 0
	for index, c := range line {
		next := columns + runeCellWidth(c)
		if next > limit {
			return line[:index], columns, true
		}
		columns = next
	}
	return line, columns, false
}

// highlightCode styles backtick spans only.
func highlightCode(text string, style, code tcell.Style) ViewLine {
	var spans ViewLine
	rest := text
	for {
		open := strings.IndexByte(rest, '`')
		if open < 0 {
			break
		}
		close := strings.IndexByte(rest[open+1:], '`')
		if close < 0 {
			break
		}
		close += open + 1
		if open > 0 {
			spans = append(spans, ViewSpan{rest[:open], style})
		}
		spans = append(spans, ViewSpan{rest[open+1 : close], code})
		rest = rest[close+1:]
	}
	if rest != "" || len(spans) == 0 {
		spans = append(spans, ViewSpan{rest, style})
	}
	return spans
}
