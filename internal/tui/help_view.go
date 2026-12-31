package tui

import (
	"slices"
	"strings"
	"unicode"

	"github.com/gdamore/tcell/v2"
)

// helpRows wraps the manual page to the width of the help panel.
func helpRows(source string, screenWidth int) []string {
	width := max(1, ModalWidthOf(screenWidth)-2) - 1
	if source != "" {
		// A report has one column of padding on each side.
		width--
	}
	var rows []string
	for _, line := range textLines(firstOf(source, HelpText)) {
		for _, row := range WordWrapLine(PlainViewLine(expandTabs(line), tcell.StyleDefault), max(1, width)) {
			var text strings.Builder
			for _, span := range row {
				text.WriteString(span.Text)
			}
			rows = append(rows, text.String())
		}
	}
	return rows
}

// helpView is the open help panel.
type helpView struct {
	// text replaces the manual page, for a report.
	text                   string
	scroll, bottom, height int
	// typing is set while the search text is edited.
	typing bool
	query  string
	match  int
}

func (h *helpView) matches(rows []string) []int {
	query := strings.ToLower(h.query)
	var found []int
	for index, row := range rows {
		if query != "" && strings.Contains(strings.ToLower(row), query) {
			found = append(found, index)
		}
	}
	return found
}

func (h *helpView) show(row int) {
	h.match = row
	h.scroll = min(max(0, row-h.height/2), h.bottom)
}

func (a *app) helpKey(key Key) {
	h := a.help
	rows := helpRows(h.text, a.canvas.Bounds().Width)
	h.scroll = min(h.scroll, h.bottom)
	cancel := key.Code == KeyEsc || key.Ctrl() && key.IsChar('c')
	if h.typing {
		switch {
		case cancel:
			h.typing, h.query = false, ""
		case key.Code == KeyEnter:
			h.typing = false
		case key.Code == KeyBackspace && h.query != "":
			runes := []rune(h.query)
			h.query = string(runes[:len(runes)-1])
		case key.Code == KeyChar && !key.Ctrl():
			h.query += string(key.Rune)
		default:
			return
		}
		if found := h.matches(rows); h.typing && len(found) > 0 {
			h.show(found[0])
		}
		return
	}
	switch {
	case cancel && h.query != "":
		h.query = ""
	case cancel:
		a.help = nil
	case key.IsChar('/'):
		h.typing, h.query = true, ""
	case key.IsChar('n') || key.IsChar('N'):
		found := h.matches(rows)
		if len(found) == 0 {
			return
		}
		if key.IsChar('n') {
			index := slices.IndexFunc(found, func(row int) bool { return row > h.match })
			h.show(found[max(index, 0)])
			return
		}
		previous := found[len(found)-1]
		for _, row := range found {
			if row < h.match {
				previous = row
			}
		}
		h.show(previous)
	case key.Code == KeyUp:
		h.scroll = max(0, h.scroll-1)
	case key.Code == KeyDown:
		h.scroll = min(h.bottom, h.scroll+1)
	case key.Code == KeyPageUp:
		h.scroll = max(0, h.scroll-10)
	case key.Code == KeyPageDown:
		h.scroll = min(h.bottom, h.scroll+10)
	case key.Code == KeyHome:
		h.scroll = 0
	case key.Code == KeyEnd:
		h.scroll = h.bottom
	}
}

// markMatches highlights the search text in one help row, ignoring ASCII case.
func markMatches(row string, query string, theme Theme) ViewLine {
	text, want := []rune(row), []rune(query)
	marked := make([]bool, len(text))
	lower := func(c rune) rune {
		if c < unicode.MaxASCII {
			return unicode.ToLower(c)
		}
		return c
	}
	for start := 0; len(want) > 0 && start+len(want) <= len(text); start++ {
		if slices.EqualFunc(text[start:start+len(want)], want, func(a, b rune) bool { return lower(a) == lower(b) }) {
			for index := range want {
				marked[start+index] = true
			}
		}
	}
	found := tcell.StyleDefault.Foreground(tcell.ColorBlack).Background(tcell.ColorYellow)
	var line ViewLine
	for start := 0; start < len(text); {
		end := start + 1
		for end < len(text) && marked[end] == marked[start] {
			end++
		}
		style := theme.Canvas()
		if marked[start] {
			style = found
		}
		line = append(line, ViewSpan{string(text[start:end]), style})
		start = end
	}
	return line
}

func (a *app) drawHelp(screen Rect, theme Theme) {
	h := a.help
	rows := helpRows(h.text, screen.Width)
	title := "Help · / find · Wheel/Up/Down scroll · Esc close"
	rect, accent := ContentModal(screen, len(rows)), TokenBorder
	if h.text != "" {
		title = "Memory · Wheel/Up/Down scroll · Esc close"
		rect, accent = PanelBelow(screen, max(screen.Height/2, 12), ModalReservedTop), TokenCyan
	}
	if h.typing {
		title = "Help · /" + h.query + " · Enter finish · Esc cancel"
	}
	a.canvas.Screen.HideCursor()
	inner := drawPanel(a.canvas, rect, title, theme, accent)
	if h.text != "" {
		inner.X, inner.Width = inner.X+1, max(0, inner.Width-1)
	}
	inner.Width = max(0, inner.Width-1)
	h.height = inner.Height
	h.bottom = max(0, len(rows)-inner.Height)
	h.scroll = min(h.scroll, h.bottom)
	for index := 0; index < inner.Height && h.scroll+index < len(rows); index++ {
		a.canvas.drawPatched(inner.X, inner.Y+index, inner.Width, markMatches(rows[h.scroll+index], h.query, theme))
	}
	// A thumb on the right border shows the position.
	if h.bottom > 0 && inner.Height > 0 {
		thumb := max(1, inner.Height*inner.Height/len(rows))
		top := h.scroll * (inner.Height - thumb) / h.bottom
		for row := top; row < top+thumb; row++ {
			a.canvas.drawPatched(inner.X+inner.Width+1, inner.Y+row, 1, PlainViewLine("█", theme.Style(TokenBorder)))
		}
	}
}
