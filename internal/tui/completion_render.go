package tui

import (
	"strings"

	"github.com/gdamore/tcell/v2"
)

type completionSpan struct {
	text  string
	style tcell.Style
}

func completionMatchRow(item CompletionItem, width int, marker string, theme Theme, chosen bool) []completionSpan {
	const prefixWidth = 2
	spanStyle := func(token Token) tcell.Style {
		if chosen {
			return theme.Selected()
		}
		return theme.Style(token).Background(theme.Color(TokenSurface))
	}
	var spans []completionSpan
	prefix := ""
	if width >= prefixWidth {
		prefix = marker + " "
	} else {
		for _, character := range marker {
			if DisplayWidth(prefix+string(character)) > width {
				break
			}
			prefix += string(character)
		}
	}
	remaining := width - DisplayWidth(prefix)
	spans = append(spans, completionSpan{prefix, spanStyle(TokenText)})
	if remaining == 0 {
		return spans
	}
	kind := item.KindLabel()
	kindWidth := DisplayWidth(kind)
	if remaining <= kindWidth {
		spans = append(spans, completionSpan{ellipsizeDisplay(kind, remaining, theme.ASCII), spanStyle(item.Kind.token())})
		return spans
	}
	spans = append(spans, completionSpan{kind, spanStyle(item.Kind.token())})
	afterType := remaining - kindWidth
	if afterType >= 2 {
		spans = append(spans, completionSpan{" |", spanStyle(TokenMuted)})
		nameRoom := afterType - 2
		if nameRoom >= 2 {
			spans = append(spans, completionSpan{" ", spanStyle(TokenMuted)})
			spans = append(spans, completionSpan{ellipsizeDisplay(item.Label, nameRoom-1, theme.ASCII), spanStyle(TokenText)})
		}
	}
	return spans
}

func completionHeaderLine(completion *Completion, theme Theme) completionSpan {
	suffix := "es"
	if len(completion.Matches) == 1 {
		suffix = ""
	}
	text := completionTitle(completion.Trigger) + " · " + itoa(len(completion.Matches)) + " match" + suffix
	return completionSpan{text, theme.Style(TokenCyan).Background(theme.Color(TokenSurface))}
}

func completionEmptyLine(completion *Completion, theme Theme) completionSpan {
	text := "No matching commands"
	switch completion.Trigger {
	case TriggerSkill:
		text = "No matching skills"
	case TriggerFile, TriggerPath:
		text = "No matching files"
	case TriggerArgument:
		text = "No matching options"
	}
	return completionSpan{text, theme.Style(TokenMuted).Background(theme.Color(TokenSurface))}
}

func completionFooterLine(completion *Completion, theme Theme) completionSpan {
	start, end := completion.VisibleWindow()
	cut := ""
	if completion.Partial {
		cut = " · partial list · Ctrl+R refresh"
	}
	var footer string
	if end-start < len(completion.Matches) {
		footer = itoa(start+1) + "-" + itoa(end) + "/" + itoa(len(completion.Matches)) + " · ↑↓ scroll" + cut
	} else {
		footer = "Tab insert · Enter send · Esc close" + cut
	}
	if theme.ASCII {
		footer = strings.ReplaceAll(strings.ReplaceAll(footer, "↑", "Up"), "↓", "Down")
	}
	return completionSpan{footer, theme.Style(TokenMuted).Background(theme.Color(TokenSurface))}
}

func itoa(value int) string {
	if value == 0 {
		return "0"
	}
	negative := value < 0
	if negative {
		value = -value
	}
	var digits [24]byte
	index := len(digits)
	for value > 0 {
		index--
		digits[index] = byte('0' + value%10)
		value /= 10
	}
	if negative {
		index--
		digits[index] = '-'
	}
	return string(digits[index:])
}

func drawCompletionSpans(canvas Canvas, area Rect, row int, spans []completionSpan) {
	if area.Width <= 0 || row < 0 || row >= area.Height {
		return
	}
	x := area.X
	y := area.Y + row
	right := area.X + area.Width
	for _, span := range spans {
		if x >= right {
			return
		}
		room := right - x
		display := ClipLine(span.text, room)
		width := DisplayWidth(display)
		if display != "" {
			canvas.Line(Rect{X: x, Y: y, Width: room, Height: 1}, display, span.style)
		}
		x += width
	}
}

// DrawCompletion renders the popup on the trusted canvas.
func DrawCompletion(canvas Canvas, completion *Completion, area Rect, colors bool) {
	if !completion.Open || area.Width <= 0 || area.Height <= 0 {
		return
	}
	theme := CurrentTheme(colors)
	canvas.Clear(area, theme.Surface())
	row := 0
	drawCompletionSpans(canvas, area, row, []completionSpan{completionHeaderLine(completion, theme)})
	row++
	if len(completion.Matches) == 0 {
		if row < area.Height {
			drawCompletionSpans(canvas, area, row, []completionSpan{completionEmptyLine(completion, theme)})
		}
		return
	}
	start, end := completion.VisibleWindow()
	for index := start; index < end && row < area.Height; index++ {
		chosen := index == completion.Selected
		marker := " "
		if chosen {
			marker = theme.Marker()
		}
		spans := completionMatchRow(completion.Matches[index], area.Width, marker, theme, chosen)
		drawCompletionSpans(canvas, area, row, spans)
		row++
	}
	if row < area.Height {
		drawCompletionSpans(canvas, area, row, []completionSpan{completionFooterLine(completion, theme)})
	}
}
