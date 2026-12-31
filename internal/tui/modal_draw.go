package tui

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"slices"
	"strconv"
	"strings"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const approvalArgumentLimit = 6

// ApprovalChoices are the rows of the approval modal in cursor order.
var ApprovalChoices = [3]string{"Allow once", "Allow and remember", "Deny"}

// ApprovalDecision maps a cursor position to the allow and remember flags. A
// position outside the list denies, so a stale cursor is safe.
func ApprovalDecision(index int) (allow, remember bool) {
	switch index {
	case 0:
		return true, false
	case 1:
		return true, true
	}
	return false, false
}

// drawPanel clears a modal, frames it, and returns the area inside the frame.
func drawPanel(canvas Canvas, rect Rect, title string, theme Theme, border Token) Rect {
	canvas.Clear(rect, theme.Surface())
	if rect.Width < 2 || rect.Height < 2 {
		return Rect{rect.X, rect.Y, 0, 0}
	}
	glyphs := []string{"┌", "┐", "└", "┘", "│", "─"}
	if theme.ASCII {
		glyphs = []string{"+", "+", "+", "+", "|", "-"}
	}
	inner := drawBox(canvas, rect, glyphs, theme.Style(border))
	canvas.drawPatched(rect.X+1, rect.Y, inner.Width, PlainViewLine(" "+Sanitize(title)+" ", theme.Style(border).Bold(true)))
	return inner
}

func approvalArgumentRows(request *protocol.ApprovalRequest, width int) []string {
	var fields map[string]any
	var raw map[string]jsontext.Value
	if json.Unmarshal(request.Arguments, &fields) != nil || fields == nil || json.Unmarshal(request.Arguments, &raw) != nil {
		return []string{"No named arguments"}
	}
	rank := func(key string) int {
		switch key {
		case "command":
			return 0
		case "path":
			return 1
		}
		return 2
	}
	keys := slices.SortedFunc(maps.Keys(fields), func(a, b string) int {
		return cmp.Or(rank(a)-rank(b), strings.Compare(a, b))
	})
	var rows []string
	for _, key := range keys {
		var display string
		lower := strings.ToLower(key)
		secret := slices.ContainsFunc([]string{"password", "token", "secret", "api_key", "authorization", "credential"}, func(word string) bool {
			return strings.Contains(lower, word)
		})
		text, isText := fields[key].(string)
		switch fields[key].(type) {
		case map[string]any, []any:
			display = "[structured value]"
		default:
			display = string(raw[key])
		}
		if isText {
			display = Sanitize(text)
		}
		if key == "content" || key == "old_text" || key == "new_text" {
			display = strconv.Itoa(len(text)) + " bytes"
		}
		if secret {
			display = "[redacted]"
		}
		rows = append(rows, WrapComposer(Sanitize(key)+": "+display, width)...)
	}
	return rows
}

// ApprovalModalRect centers the modal. The height follows the wrapped
// arguments, and the choices stay at the bottom.
func ApprovalModalRect(screen Rect, request *protocol.ApprovalRequest) Rect {
	width := min(ModalWidthOf(screen.Width), 90, screen.Width)
	rows := min(max(len(approvalArgumentRows(request, max(1, width-4))), 1), approvalArgumentLimit)
	// Borders, tool row, label row, arguments, gap, three choices, hint.
	height := min(rows+9, screen.Height)
	return Rect{screen.X + (screen.Width-width)/2, screen.Y + (screen.Height-height)/2, width, height}
}

// ApprovalChoiceRect is the row of one choice inside the modal.
func ApprovalChoiceRect(rect Rect, index int) (Rect, bool) {
	count := len(ApprovalChoices)
	if index < 0 || index >= count || rect.Width < 3 || rect.Height < 6 {
		return Rect{}, false
	}
	y := rect.Y + rect.Height - 1 - (count + 1 - index)
	return Rect{rect.X + 1, y, rect.Width - 2, 1}, y >= 0
}

// ApprovalChoiceAt maps a click to the choice under the pointer.
func ApprovalChoiceAt(rect Rect, column, row int) (int, bool) {
	for index := range ApprovalChoices {
		if choice, ok := ApprovalChoiceRect(rect, index); ok && column >= choice.X && column < choice.X+choice.Width && row == choice.Y {
			return index, true
		}
	}
	return 0, false
}

// DrawApproval paints the approval modal and records its area for clicks.
func (s *ClientState) DrawApproval(canvas Canvas, screen Rect, theme Theme) {
	s.ApprovalArea = nil
	request := s.Approval
	if request == nil {
		return
	}
	rect := ApprovalModalRect(screen, request)
	s.ApprovalArea = &rect
	inner := drawPanel(canvas, rect, "Approval required", theme, TokenCyan)
	if inner.Width == 0 || inner.Height == 0 {
		return
	}
	text, muted := theme.Style(TokenText), theme.Style(TokenMuted)
	lines := []ViewLine{
		{{"Tool  ", muted}, {ellipsize(request.Name, inner.Width-6, theme.ASCII), text}},
		PlainViewLine("Arguments", muted),
	}
	rows := approvalArgumentRows(request, inner.Width)
	budget := min(approvalArgumentLimit, max(0, inner.Height-7))
	if len(rows) > budget {
		shown := max(0, budget-1)
		hidden := len(rows) - shown
		rows = rows[:shown]
		if budget > 0 {
			rows = append(rows, ellipsize("… "+strconv.Itoa(hidden)+" rows hidden", inner.Width, theme.ASCII))
		}
	}
	for _, row := range rows {
		lines = append(lines, PlainViewLine(row, text))
	}
	for i, line := range lines[:min(len(lines), inner.Height)] {
		canvas.drawPatched(inner.X, inner.Y+i, inner.Width, line)
	}
	for index, label := range ApprovalChoices {
		row, ok := ApprovalChoiceRect(rect, index)
		if !ok {
			continue
		}
		marker, style := " ", text
		if index == s.ApprovalCursor {
			marker, style = theme.Marker(), theme.Selected()
		}
		canvas.drawPatched(row.X, row.Y, row.Width, PlainViewLine(ellipsize(marker+" "+label, inner.Width, theme.ASCII), style))
	}
	hint := ellipsize("Up/Down choose | Enter confirm | Esc deny", inner.Width, theme.ASCII)
	canvas.drawPatched(inner.X, inner.Y+inner.Height-1, inner.Width, PlainViewLine(hint, muted))
}

func (f *QuestionForm) optionLines(theme Theme, width int) []ViewLine {
	row := func(selected bool, text string) ViewLine {
		style := theme.Style(TokenText)
		if selected {
			style = theme.Selected()
		}
		return PlainViewLine(text, style)
	}
	marker := func(selected bool) string {
		if selected {
			return theme.Marker()
		}
		return " "
	}
	var lines []ViewLine
	for index, option := range f.Question.Options {
		selected := index == f.selected && !f.editing
		box := " "
		if slices.Contains(f.choices, index) || selected && !f.Question.Multiple {
			box = "x"
		}
		lines = append(lines, row(selected, marker(selected)+" ["+box+"] "+Sanitize(option)))
	}
	if !f.Question.AllowCustom {
		return lines
	}
	selected := f.editing || f.selected == f.customIndex()
	if !f.editing && f.custom == "" {
		text := "  [ ] Type your own answer"
		if selected {
			text = marker(true) + " [ ] Type your own answer (Enter)"
		}
		return append(lines, row(selected, text))
	}
	rows := f.customRows(width)
	for index, text := range rows {
		if index == 0 {
			box := " "
			if f.editing {
				box = "x"
			}
			text = marker(selected) + " [" + box + "] Custom: " + text
		} else {
			text = strings.Repeat(" ", questionCustomPrefixWidth) + text
		}
		if f.editing && index == len(rows)-1 {
			text += "_"
		}
		lines = append(lines, row(selected, text))
	}
	return lines
}

// Draw paints the question in the composer area. It is not a permission grant.
func (f *QuestionForm) Draw(canvas Canvas, area Rect, theme Theme) {
	if area.Width <= 0 || area.Height <= 0 {
		return
	}
	canvas.Clear(area, theme.Surface())
	rail := "█"
	if theme.ASCII || theme.Mode == ColorNone {
		rail = "|"
	}
	for y := area.Y; y < area.Y+area.Height; y++ {
		canvas.drawPatched(area.X, y, 1, PlainViewLine(rail, theme.Style(TokenCyan)))
	}
	if area.Width <= 2 {
		return
	}
	x, width := area.X+2, area.Width-2
	canvas.drawPatched(x, area.Y, width, PlainViewLine("QUESTION · not a permission grant", theme.Style(TokenMuted)))
	body := area.Height - 1
	if body <= 0 {
		return
	}
	questionHeight := min(body, 2)
	var question []ViewLine
	for _, line := range strings.Split(Sanitize(f.Question.Text), "\n") {
		question = append(question, WordWrapLine(PlainViewLine(line, tcell.StyleDefault), width)...)
	}
	draw := func(y, height, scroll int, lines []ViewLine) {
		for i := 0; i < height && scroll+i < len(lines); i++ {
			canvas.drawPatched(x, y+i, width, lines[scroll+i])
		}
	}
	draw(area.Y+1, questionHeight, int(f.scroll), question)
	if options := body - questionHeight; options > 0 {
		draw(area.Y+1+questionHeight, options, f.optionsScroll(options, width), f.optionLines(theme, width))
	}
}
