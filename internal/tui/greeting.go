package tui

import (
	_ "embed"
	"os"
	"strings"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

//go:embed data/greeting.rgba
var greetingPixels []byte

const (
	greetingLogoWidth = 16
	greetingLogoRows  = 7
	greetingLogoGap   = 3
	// NativeTextIndent reserves the image and gap beside native greeting text.
	NativeTextIndent = greetingLogoWidth + greetingLogoGap
)

type GreetingLayout struct {
	Logo *Rect
	Text Rect
}

func GreetingPlacement(area Rect, enabled bool) GreetingLayout {
	return GreetingPlacementWithGraphics(area, enabled, false)
}

func GreetingPlacementWithGraphics(area Rect, enabled, native bool) GreetingLayout {
	rows := greetingLogoRows
	if native {
		rows = 8
	}
	width, height, gap := 0, 0, 0
	if enabled && area.Width >= 50 && area.Height >= rows {
		width, height, gap = greetingLogoWidth, rows, 19
	} else if enabled && area.Width >= 32 && area.Height >= rows+6 {
		return GreetingLayout{
			Logo: &Rect{X: area.X + (area.Width-greetingLogoWidth)/2, Y: area.Y, Width: greetingLogoWidth, Height: rows},
			Text: Rect{X: area.X, Y: area.Y + rows + 1, Width: area.Width, Height: area.Height - rows - 1},
		}
	} else {
		return GreetingLayout{Logo: nil, Text: area}
	}
	top := (height - 4) / 2
	return GreetingLayout{
		Logo: &Rect{X: area.X, Y: area.Y, Width: width, Height: height},
		Text: Rect{X: area.X + gap, Y: area.Y + top, Width: area.Width - gap, Height: area.Height - top},
	}
}

func greetingPixelsEnabledWithTheme(theme Theme) bool {
	_, noImages := os.LookupEnv("SPORE_NO_IMAGES")
	return !theme.ASCII && theme.Mode != ColorNone && !noImages
}

func greetingImagesEnabled(state *ClientState) bool {
	return greetingPixelsEnabledWithTheme(CurrentTheme(state.Preferences.Colors))
}

func NativeGreetingLogo(area Rect, state *ClientState) *Rect {
	return GreetingPlacementWithGraphics(area, greetingImagesEnabled(state), true).Logo
}

func NativeGreetingLogoWithTheme(area Rect, _ *ClientState, theme Theme) *Rect {
	return GreetingPlacementWithGraphics(area, greetingPixelsEnabledWithTheme(theme), true).Logo
}

func greetingDarkBackground() RGB {
	dark := Theme{Mode: ColorTrueColor}
	red, green, blue := dark.Color(TokenBg).RGB()
	return RGB{uint8(red), uint8(green), uint8(blue)}
}

func compositeGreeting(channels [3]uint32, alpha uint32, background RGB) RGB {
	denominator := uint32(255)
	return RGB{
		uint8((channels[0] + uint32(background.R)*(denominator-alpha)) / denominator),
		uint8((channels[1] + uint32(background.G)*(denominator-alpha)) / denominator),
		uint8((channels[2] + uint32(background.B)*(denominator-alpha)) / denominator),
	}
}

func greetingPixel(x, y int, background RGB) RGB {
	offset := (y*greetingLogoWidth + x) * 4
	if offset < 0 || offset+4 > len(greetingPixels) {
		return background
	}
	pixel := greetingPixels[offset : offset+4]
	alpha := uint32(pixel[3])
	return compositeGreeting([3]uint32{
		uint32(pixel[0]) * alpha,
		uint32(pixel[1]) * alpha,
		uint32(pixel[2]) * alpha,
	}, alpha, background)
}

func greetingLogoRow(row int, background RGB) ViewLine {
	line := make(ViewLine, 0, greetingLogoWidth)
	for x := 0; x < greetingLogoWidth; x++ {
		foreground := greetingPixel(x, row*2, background)
		backgroundPixel := greetingPixel(x, row*2+1, background)
		glyph := "▀"
		if foreground == background && backgroundPixel == background {
			glyph = " "
		}
		style := tcell.StyleDefault.
			Foreground(tcell.NewRGBColor(int32(foreground.R), int32(foreground.G), int32(foreground.B))).
			Background(tcell.NewRGBColor(int32(backgroundPixel.R), int32(backgroundPixel.G), int32(backgroundPixel.B)))
		line = append(line, ViewSpan{glyph, style})
	}
	return line
}

func wrapGreetingCharacters(text string, width int) []string {
	if width < 1 {
		width = 1
	}
	var rows []string
	var row strings.Builder
	used := 0
	for _, character := range text {
		next := runeCellWidth(character)
		if used > 0 && used+next > width {
			rows = append(rows, row.String())
			row.Reset()
			used = 0
		}
		row.WriteRune(character)
		used += next
	}
	if row.Len() > 0 || len(rows) == 0 {
		rows = append(rows, row.String())
	}
	return rows
}

type styledGreetingRow struct {
	text  string
	style tcell.Style
}

func greetingRows(state *ClientState) []styledGreetingRow {
	theme := CurrentTheme(state.Preferences.Colors)
	textStyle := theme.Style(TokenText)
	session := "initializing..."
	if value, ok := snapshotString(state.Snapshot["session"]); ok {
		session = value
	}
	session = Sanitize(session)
	return []styledGreetingRow{
		{"Spore - v" + protocol.SporeVersion, theme.Style(TokenCyan).Bold(true)},
		{"Session: " + session, textStyle},
		{"/ commands", textStyle},
		{"/new  /resume  /login  /model  /settings", textStyle},
	}
}

func wrappedGreeting(state *ClientState, width int) []styledGreetingRow {
	var rows []styledGreetingRow
	for _, row := range greetingRows(state) {
		for _, text := range wrapGreetingCharacters(row.text, width) {
			rows = append(rows, styledGreetingRow{text, row.style})
		}
	}
	return rows
}

// GreetingFirstPage reports whether the greeting belongs at the top of page one.
func GreetingFirstPage(state *ClientState) bool {
	page := state.Pages
	if page == nil {
		return true
	}
	if page.Offset != 0 {
		return false
	}
	if page.Index != nil {
		return *page.Index == 0
	}
	return page.Total <= 1
}

func TranscriptNative(area Rect, state *ClientState, native, atTop bool) *Rect {
	return TranscriptNativeWithTheme(area, state, native, atTop, CurrentTheme(state.Preferences.Colors))
}

func TranscriptNativeWithTheme(area Rect, state *ClientState, native, atTop bool, theme Theme) *Rect {
	if !native || !GreetingFirstPage(state) || !atTop || !greetingPixelsEnabledWithTheme(theme) ||
		area.Width < 16 || area.Height < 8 {
		return nil
	}
	return &Rect{X: area.X, Y: area.Y, Width: 16, Height: 8}
}

func TranscriptTextLines(state *ClientState, width int) []ViewLine {
	if width < 1 {
		width = 1
	}
	var lines []ViewLine
	for _, row := range wrappedGreeting(state, width) {
		lines = append(lines, ViewLine{{row.text, row.style}})
	}
	lines = append(lines, ViewLine{})
	return lines
}

func TranscriptNativeLines(state *ClientState, width, indent int) []ViewLine {
	if width < 1 {
		width = 1
	}
	if indent < 0 {
		indent = 0
	}
	if indent > width {
		indent = width
	}
	if width < 40 || width <= indent {
		lines := make([]ViewLine, 9)
		return append(lines, TranscriptTextLines(state, width)...)
	}
	lines := []ViewLine{{}}
	prefix := strings.Repeat(" ", indent)
	for _, row := range wrappedGreeting(state, width-indent) {
		if len(lines) == 9 {
			break
		}
		lines = append(lines, ViewLine{{prefix + row.text, row.style}})
	}
	for len(lines) < 9 {
		lines = append(lines, ViewLine{})
	}
	return lines
}

func TranscriptLines(state *ClientState, width int) []ViewLine {
	if width < 1 {
		width = 1
	}
	var lines []ViewLine
	if greetingImagesEnabled(state) && width >= 32 {
		lines = logoTranscriptLines(state, width)
	} else {
		lines = textTranscriptLines(state, width)
	}
	return append(lines, ViewLine{})
}

func logoTranscriptLines(state *ClientState, width int) []ViewLine {
	background := greetingDarkBackground()
	if width >= 50 {
		return logoBesideGreeting(state, width, background)
	}
	var lines []ViewLine
	for row := 0; row < greetingLogoRows; row++ {
		lines = append(lines, greetingLogoRow(row, background))
	}
	lines = append(lines, ViewLine{})
	for _, row := range wrappedGreeting(state, width) {
		lines = append(lines, ViewLine{{row.text, row.style}})
	}
	return lines
}

func logoBesideGreeting(state *ClientState, width int, background RGB) []ViewLine {
	rows := wrappedGreeting(state, width-greetingLogoWidth-greetingLogoGap)
	count := max(greetingLogoRows+1, len(rows)+1)
	lines := make([]ViewLine, 0, count)
	for row := 0; row < count; row++ {
		var spans ViewLine
		if row < greetingLogoRows {
			spans = append(spans, greetingLogoRow(row, background)...)
		} else {
			spans = append(spans, ViewSpan{strings.Repeat(" ", greetingLogoWidth), tcell.StyleDefault})
		}
		if row >= 1 && row-1 < len(rows) {
			spans = append(spans, ViewSpan{strings.Repeat(" ", greetingLogoGap), tcell.StyleDefault})
			spans = append(spans, ViewSpan{rows[row-1].text, rows[row-1].style})
		}
		lines = append(lines, spans)
	}
	return lines
}

func textTranscriptLines(state *ClientState, width int) []ViewLine {
	var lines []ViewLine
	for _, row := range wrappedGreeting(state, width) {
		lines = append(lines, ViewLine{{row.text, row.style}})
	}
	return lines
}

// DrawGreeting renders the greeting screen into the safe canvas and returns
// the native logo rectangle when requested and available.
func DrawGreeting(canvas Canvas, area Rect, state *ClientState) *Rect {
	return DrawGreetingWithGraphics(canvas, area, state, false)
}

func DrawGreetingWithGraphics(canvas Canvas, area Rect, state *ClientState, requestedNative bool) *Rect {
	return DrawGreetingWithGraphicsTheme(canvas, area, state, requestedNative, CurrentTheme(state.Preferences.Colors))
}

func DrawGreetingWithGraphicsTheme(canvas Canvas, area Rect, state *ClientState, requestedNative bool, theme Theme) *Rect {
	canvas.Clear(area, theme.Canvas())
	native := requestedNative && GreetingPlacementWithGraphics(area, true, true).Logo != nil
	layout := GreetingPlacementWithGraphics(area, greetingPixelsEnabledWithTheme(theme), native)
	if layout.Logo != nil && !native {
		background := greetingDarkBackground()
		logo := *layout.Logo
		for row := 0; row < logo.Height; row++ {
			line := greetingLogoRow(row, background)
			canvas.DrawViewLine(logo, row, line)
		}
	}
	session := "initializing..."
	if value, ok := snapshotString(state.Snapshot["session"]); ok {
		session = value
	}
	session = Sanitize(session)
	base := theme.Style(TokenText).Background(theme.Color(TokenBg))
	titleStyle := theme.Style(TokenCyan).Bold(true).Background(theme.Color(TokenBg))
	rows := []ViewLine{
		PlainViewLine("Spore - v"+protocol.SporeVersion, titleStyle),
		PlainViewLine("Session: "+session, base),
		PlainViewLine("/ commands", base),
		PlainViewLine("/new  /resume  /login  /model  /settings", base),
	}
	var drawn []ViewLine
	for _, line := range rows {
		text := line.Text()
		for _, wrapped := range WrapDisplayLines(text, max(1, layout.Text.Width)) {
			drawn = append(drawn, PlainViewLine(wrapped, line[0].Style))
		}
	}
	textArea := layout.Text
	textArea.Height = min(textArea.Height, len(drawn))
	canvas.DrawViewLines(textArea, drawn)
	textBottom := layout.Text.Y
	for row := 0; row < len(drawn); row++ {
		y := layout.Text.Y + row
		if y >= layout.Text.Y+layout.Text.Height {
			break
		}
		found := false
		for x := layout.Text.X; x < layout.Text.X+layout.Text.Width; x++ {
			text, _, _ := canvas.Screen.Get(x, y)
			if strings.TrimSpace(text) != "" {
				found = true
				break
			}
		}
		if found {
			textBottom = y + 1
		}
	}
	promptY := textBottom
	if layout.Logo != nil {
		logoBottom := layout.Logo.Y + layout.Logo.Height
		if logoBottom > promptY {
			promptY = logoBottom
		}
	}
	promptY++
	if promptY < area.Y+area.Height {
		promptArea := Rect{X: area.X, Y: promptY, Width: area.Width, Height: area.Y + area.Height - promptY}
		promptStyle := theme.Style(TokenMuted).Background(theme.Color(TokenBg))
		var promptLines []ViewLine
		for _, text := range WrapDisplayLines("What would you like to work on?", max(1, promptArea.Width)) {
			promptLines = append(promptLines, PlainViewLine(text, promptStyle))
		}
		canvas.DrawViewLines(promptArea, promptLines)
	}
	if native {
		return layout.Logo
	}
	return nil
}
