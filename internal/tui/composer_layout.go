package tui

import (
	"strings"
	"unicode/utf8"

	"github.com/rivo/uniseg"
)

type Caret struct{ Row, Column int }

// WrappedInput is immutable geometry, shared by repeated renders until an edit.
type WrappedInput struct {
	Rows          []string
	LogicalStarts []int
	End           Caret
}
type cachedComposerLayout struct {
	width  int
	layout *WrappedInput
}
type editorLayoutCache struct {
	valid         bool
	revision      uint64
	text          string
	layouts       []cachedComposerLayout
	caretValid    bool
	cursor, width int
	caret         Caret
}

func expandComposerTabs(text string) string {
	var out strings.Builder
	column := 0
	for _, c := range text {
		if c == '\t' {
			spaces := 4 - column%4
			out.WriteString(strings.Repeat(" ", spaces))
			column += spaces
		} else {
			out.WriteRune(c)
			column += uniseg.StringWidth(string(c))
		}
	}
	return out.String()
}

// WrapComposer wraps at ASCII space boundaries, hard-splitting overlong words
// only between graphemes. A glyph wider than a tiny window occupies its own row
// rather than being split or causing a nonterminating wrapping loop.
func WrapComposer(text string, width int) []string {
	width = max(1, width)
	var rows []string
	for _, line := range strings.Split(Sanitize(text), "\n") {
		line = expandComposerTabs(line)
		var current strings.Builder
		used := 0
		for chunk := range strings.SplitAfterSeq(line, " ") {
			cells := uniseg.StringWidth(chunk)
			if cells <= max(0, width-used) {
				current.WriteString(chunk)
				used += cells
				continue
			}
			if used > 0 {
				rows = append(rows, current.String())
				current.Reset()
				used = 0
			}
			if cells <= width {
				current.WriteString(chunk)
				used = cells
				continue
			}
			g := newGraphemes(chunk)
			for g.Next() {
				cells := g.Width()
				if used+cells > width && current.Len() > 0 {
					rows = append(rows, current.String())
					current.Reset()
					used = 0
				}
				current.WriteString(g.Str())
				used += cells
			}
		}
		rows = append(rows, current.String())
	}
	return rows
}
func CaretPosition(text string, width int) Caret {
	width = max(1, width)
	rows := WrapComposer(text, width)
	last := len(rows) - 1
	cells := uniseg.StringWidth(rows[last])
	if cells >= width {
		return Caret{last + 1, 0}
	}
	return Caret{last, cells}
}
func (e *Editor) syncLayout() {
	if !e.layoutCache.valid || e.layoutCache.revision != e.bufferRevision {
		e.layoutCache = editorLayoutCache{valid: true, revision: e.bufferRevision, text: Sanitize(e.Text())}
	}
}
func (e *Editor) WrappedInput(width int) *WrappedInput {
	width = max(1, width)
	e.syncLayout()
	cache := &e.layoutCache
	for _, item := range cache.layouts {
		if item.width == width {
			return item.layout
		}
	}
	wrapped := &WrappedInput{}
	for _, line := range strings.Split(cache.text, "\n") {
		wrapped.LogicalStarts = append(wrapped.LogicalStarts, len(wrapped.Rows))
		wrapped.Rows = append(wrapped.Rows, WrapComposer(line, width)...)
	}
	last := len(wrapped.Rows) - 1
	cells := uniseg.StringWidth(wrapped.Rows[last])
	if cells >= width {
		wrapped.End = Caret{last + 1, 0}
	} else {
		wrapped.End = Caret{last, cells}
	}
	if len(cache.layouts) == 2 {
		cache.layouts = cache.layouts[1:]
	}
	cache.layouts = append(cache.layouts, cachedComposerLayout{width, wrapped})
	return wrapped
}
func (e *Editor) WrappedCaret(width int) Caret {
	width = max(1, width)
	if e.cursor == len(e.buffer) {
		return e.WrappedInput(width).End
	}
	e.syncLayout()
	cache := &e.layoutCache
	if cache.caretValid && cache.cursor == e.cursor && cache.width == width {
		return cache.caret
	}
	cache.caret = CaretPosition(e.BeforeCursor(), width)
	cache.cursor = e.cursor
	cache.width = width
	cache.caretValid = true
	return cache.caret
}
func (e *Editor) visualRowBounds(width int) (int, int) {
	layout := e.WrappedInput(width)
	lineStart, lineEnd := e.lineStart(e.cursor), e.lineEnd(e.cursor)
	line := 0
	for _, c := range e.buffer[:lineStart] {
		if c == '\n' {
			line++
		}
	}
	firstRow := layout.LogicalStarts[line]
	afterRows := len(layout.Rows)
	if line+1 < len(layout.LogicalStarts) {
		afterRows = layout.LogicalStarts[line+1]
	}
	rows := layout.Rows[firstRow:afterRows]
	offsets := make([]int, 0, lineEnd-lineStart+1)
	offset, column := 0, 0
	for _, c := range e.buffer[lineStart:lineEnd] {
		offsets = append(offsets, offset)
		if Sanitize(string(c)) == "" {
			continue
		}
		if c == '\t' {
			spaces := 4 - column%4
			offset += spaces
			column += spaces
		} else {
			offset++
			column += uniseg.StringWidth(string(c))
		}
	}
	offsets = append(offsets, offset)
	at := offsets[e.cursor-lineStart]
	rowStart, rowEnd, total := 0, 0, 0
	last := true
	for i, row := range rows {
		next := total + utf8.RuneCountInString(row)
		if at < next {
			rowStart, rowEnd, last = total, next, i+1 == len(rows)
			break
		}
		rowStart, rowEnd = total, next
		total = next
	}
	first := func(target int) int {
		for i, v := range offsets {
			if v >= target {
				return i
			}
		}
		return -1
	}
	start := max(0, first(rowStart))
	end := lineEnd - lineStart
	if !last {
		if next := first(rowEnd); next >= 0 {
			end = max(0, next-1)
		}
		end = max(end, start)
	}
	return lineStart + start, lineStart + end
}
func (e *Editor) HomeVisual(width int, extend bool) {
	start, _ := e.visualRowBounds(width)
	e.MoveTo(start, extend)
}
func (e *Editor) EndVisual(width int, extend bool) {
	_, end := e.visualRowBounds(width)
	e.MoveTo(end, extend)
}
