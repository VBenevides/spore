package tui

import (
	"math"
	"path"
	"strconv"
	"strings"
	"unicode"

	"github.com/gdamore/tcell/v2"
)

const (
	collapsedBodyRows   = 4
	collapsedHeaderRows = 5
	maxAttachments      = 8
)

// TableRow is a table row that wrapped onto several lines.
type TableRow struct {
	// Line is the index of its first line.
	Line int
	// Cells has, for each line, the first column and text width of each cell.
	Cells [][][2]int
}

// RenderOutput is one rendered block.
type RenderOutput struct {
	Lines []ViewLine
	Links []RenderedLink
	// HeaderRows makes every wrapped header row a click target.
	HeaderRows int
	// Joins are lines that continue the line above. Copied text joins them.
	Joins     []int
	TableRows []TableRow
	// Background fills the cells after each line. The last line of a normal
	// block is a blank separator that keeps the canvas background.
	Background tcell.Color
	// Images are native placements. Line is their first row.
	Images []sectionImage
}

type sectionImage struct {
	Line  int
	Image NativeImage
}

// RenderOptions selects the layout of a section.
type RenderOptions struct {
	Width     int
	Expanded  bool
	Theme     Theme
	Workspace string
	// Images draws thumbnails. Without a store only captions show.
	Images *imageStore
	place  imagePlace
}

func blockBackground(kind string) Token {
	switch kind {
	case KindUser:
		return TokenUserBlock
	case KindTool, KindExec:
		return TokenToolBlock
	case KindError:
		return TokenErrorBlock
	case KindSkill:
		return TokenSkillBlock
	case KindTimer:
		return TokenTimerBlock
	case KindNotice:
		return TokenSurface
	case KindCommand:
		return TokenBlue
	case KindJob:
		return TokenWarning
	}
	return TokenBg
}

func gutterToken(kind string) Token {
	switch kind {
	case KindUser, KindExec:
		return TokenOrange
	case KindTool:
		return TokenMint
	case KindError:
		return TokenError
	case KindSkill:
		return TokenViolet
	case KindTimer:
		return TokenPink
	case KindNotice:
		return TokenMuted
	case KindCommand:
		return TokenCyan
	case KindJob:
		return TokenWarning
	}
	return TokenBg
}

type blockRenderer struct {
	kind      string
	options   RenderOptions
	out       *RenderOutput
	rows      int
	shown     int
	truncated bool
	code      bool
	// fence is the indentation of the open code fence.
	fence int
	// inlineImages bounds Markdown previews in one assistant section.
	inlineImages int
}

func (r *blockRenderer) contentWidth() int { return max(1, r.options.Width-2) }

// push adds the one-cell gutter and the block background. The bold and italic
// of the line style also cover the gutter.
func (r *blockRenderer) push(line ViewLine, base tcell.Style) {
	theme := r.options.Theme
	color := theme.Color(gutterToken(r.kind))
	background := r.out.Background
	bar := ViewSpan{"█", tcell.StyleDefault.Foreground(color).Background(background)}
	if theme.ASCII || theme.Mode == ColorNone {
		bar = ViewSpan{"|", tcell.StyleDefault.Foreground(color).Background(background)}
	}
	row := append(ViewLine{bar, {" ", tcell.StyleDefault.Background(background)}}, line...)
	for i := 2; i < len(row); i++ {
		row[i].Style = row[i].Style.Background(background)
	}
	addEmphasis(row, base)
	r.out.Lines = append(r.out.Lines, row)
}

func (r *blockRenderer) pushWrapped(parts []ViewLine, base tcell.Style) {
	for i, part := range parts {
		if i > 0 {
			r.out.Joins = append(r.out.Joins, len(r.out.Lines))
		}
		r.push(part, base)
	}
}

// toolCaption drops the replay label and the status suffix.
func toolCaption(first string) string {
	title, found := strings.CutPrefix(first, "TOOL ")
	if !found {
		title = strings.TrimPrefix(first, "ERROR ")
	}
	for _, suffix := range []string{" · running", " · completed", " · failed"} {
		if cut, ok := strings.CutSuffix(title, suffix); ok {
			title = cut
			break
		}
	}
	if command, ok := strings.CutPrefix(title, "bash $ "); ok {
		return "$ " + command
	}
	return title
}

func headerSpans(kind, label string, token Token, caption string, theme Theme) ViewLine {
	accent := theme.Style(token).Bold(true)
	if kind != KindTool && kind != KindError {
		if label != "" {
			caption = label + " " + caption
		}
		return PlainViewLine(caption, accent)
	}
	var spans ViewLine
	if label != "" {
		spans = append(spans, ViewSpan{label + " ", accent})
	}
	quiet := theme.Style(TokenGrey)
	if command, ok := strings.CutPrefix(caption, "$ "); ok {
		return append(spans, ViewSpan{"$ ", accent}, ViewSpan{command, quiet})
	}
	name, rest, _ := strings.Cut(caption, " ")
	spans = append(spans, ViewSpan{name, accent})
	if rest != "" {
		spans = append(spans, ViewSpan{" " + rest, quiet})
	}
	return spans
}

type renderHeader struct {
	offset, rows, hidden int
	diff                 bool
}

func (r *blockRenderer) header(lines []string, folded bool) renderHeader {
	var label string
	var token Token
	switch r.kind {
	case KindTool:
		token = TokenMint
	case KindError:
		label, token = "ERROR", TokenError
	case KindSkill:
		label, token = "SKILL", TokenViolet
	default:
		return renderHeader{}
	}
	caption := ""
	if len(lines) > 0 {
		caption = lines[0]
	}
	diff := false
	if r.kind == KindSkill {
		caption = strings.TrimPrefix(caption, "SKILL ")
	} else {
		caption = toolCaption(caption)
		diff = strings.HasPrefix(caption, "edit ")
	}
	base := tcell.StyleDefault
	if r.kind == KindSkill {
		base = base.Bold(true)
	}
	wrapped := wrapCells(headerSpans(r.kind, label, token, caption, r.options.Theme), r.contentWidth())
	header := renderHeader{offset: 1, rows: len(wrapped), diff: diff}
	if folded && header.rows > collapsedHeaderRows {
		header.hidden = header.rows - collapsedHeaderRows
		header.rows = collapsedHeaderRows
		wrapped = wrapped[:collapsedHeaderRows]
	}
	r.pushWrapped(wrapped, base)
	return header
}

func (r *blockRenderer) diff(line *diffLine) {
	theme := r.options.Theme
	spans := ViewLine{{line.prefix, theme.Style(line.prefixToken)}}
	for _, segment := range line.segments {
		spans = append(spans, ViewSpan{segment.text, theme.Style(segment.token)})
	}
	wrapped := wrapCells(spans, r.contentWidth())
	take := min(len(wrapped), r.rows)
	r.pushWrapped(wrapped[:take], tcell.StyleDefault)
	r.rows -= take
	r.shown++
	r.truncated = r.truncated || take < len(wrapped)
}

// plainToken colors only edit previews as diffs. Write previews stay plain.
func plainToken(kind string, diff bool, body string) Token {
	if diff && strings.HasPrefix(body, "+") && !strings.HasPrefix(body, "+++") {
		return TokenMint
	}
	if diff && strings.HasPrefix(body, "-") && !strings.HasPrefix(body, "---") {
		return TokenError
	}
	if diff && strings.HasPrefix(body, "@@") {
		return TokenCyan
	}
	switch kind {
	case KindThinking:
		return TokenGrey
	case KindAssistant:
		return TokenTextBright
	case KindCommand:
		return TokenBg
	case KindJob:
		return TokenWarning
	}
	return TokenText
}

// assistantLine renders the block-level Markdown of an answer. It returns the
// spans and the line style.
func (r *blockRenderer) assistantLine(body string, context *inlineContext) (ViewLine, tcell.Style) {
	theme := r.options.Theme
	trimmed := strings.TrimLeftFunc(body, unicode.IsSpace)
	if info, ok := strings.CutPrefix(trimmed, "```"); ok {
		if r.code {
			r.code = false
			return PlainViewLine("```", theme.Style(TokenMuted)), tcell.StyleDefault
		}
		r.code = true
		r.fence = len(body) - len(strings.TrimLeft(body, " "))
		caption := "```"
		if name := strings.TrimSpace(info); name != "" {
			caption += " " + name
		}
		style := theme.Style(TokenMint).Bold(true)
		return PlainViewLine(caption, style), style
	}
	if r.code {
		// The indentation of the fence, as under a list item, is not code.
		indent := len(body) - len(strings.TrimLeft(body, " "))
		return PlainViewLine(body[min(indent, r.fence):], theme.Style(TokenText)), tcell.StyleDefault
	}
	if heading, ok := strings.CutPrefix(trimmed, "#"); ok {
		heading = strings.TrimLeftFunc(strings.TrimLeft(heading, "#"), unicode.IsSpace)
		return context.line(heading, theme.Title(), 0), theme.Title()
	}
	if quote, ok := strings.CutPrefix(trimmed, ">"); ok {
		style := theme.Style(TokenMuted).Italic(true)
		line := context.line(strings.TrimLeftFunc(quote, unicode.IsSpace), style, 0)
		return append(ViewLine{{"▎ ", theme.Style(TokenTeal)}}, line...), style
	}
	item, ok := strings.CutPrefix(trimmed, "- ")
	if !ok {
		item, ok = strings.CutPrefix(trimmed, "* ")
	}
	if ok {
		line := context.line(item, theme.Style(TokenTextBright), 0)
		return append(ViewLine{{"• ", theme.Accent()}}, line...), tcell.StyleDefault
	}
	return context.line(body, theme.Style(TokenTextBright), 0), tcell.StyleDefault
}

func (r *blockRenderer) plain(line string, diff bool) {
	theme := r.options.Theme
	width := r.contentWidth()
	body, columns, clipped := clipToColumns(line, width, r.rows)
	r.truncated = r.truncated || clipped
	r.rows -= min((max(1, columns)-1)/width+1, r.rows)
	r.shown++
	context := inlineContext{theme: theme, code: theme.Style(TokenMint), workspace: r.options.Workspace}
	var spans ViewLine
	base := tcell.StyleDefault
	switch r.kind {
	case KindAssistant:
		spans, base = r.assistantLine(body, &context)
	case KindThinking:
		spans = inlineLine(body, theme.Style(TokenGrey), theme)
	default:
		spans = highlightCode(body, theme.Style(plainToken(r.kind, diff, body)), theme.Style(TokenMint))
	}
	r.out.Links = append(r.out.Links, wrappedLinks(spans.Text(), context.links, width, len(r.out.Lines))...)
	r.pushWrapped(wrapCells(spans, width), base)
	if r.kind == KindAssistant && !r.code && r.inlineImages < maxAttachments {
		if target, ok := markdownImage(line); ok {
			r.inlineImages++
			label, safe := markdownImageLabel(r.options.place, target)
			if !safe || !r.thumbnail(label) {
				caption := PlainViewLine("[Image preview unavailable]", theme.Style(TokenMuted))
				r.pushWrapped(wrapCells(caption, width), tcell.StyleDefault)
			}
		}
	}
}

func (r *blockRenderer) body(lines []string, header renderHeader, folded bool) {
	theme := r.options.Theme
	layouts := tableLayouts(lines, theme, r.contentWidth())
	diffs := make([]*diffLine, len(lines))
	if header.diff {
		diffs = diffHighlights(lines, header.offset)
	}
	for index := header.offset; index < len(lines); index++ {
		line := lines[index]
		if layout := layouts[index]; layout != nil {
			if cells := tableCells(line); cells != nil {
				rows, positions := tableRows(cells, layout, theme)
				if len(rows) > 1 {
					r.out.TableRows = append(r.out.TableRows, TableRow{len(r.out.Lines), positions})
				}
				for _, row := range rows {
					r.push(row, tcell.StyleDefault)
				}
				r.shown++
				r.rows = max(0, r.rows-1)
				continue
			}
		}
		if folded && strings.TrimSpace(line) == "" {
			continue
		}
		// The input of a call takes rows of its own, so it never hides the output.
		if folded && index == header.offset && r.toolInput(line) {
			continue
		}
		if r.rows == 0 {
			r.truncated = true
			return
		}
		if diffs[index] != nil {
			r.diff(diffs[index])
		} else {
			r.plain(line, header.diff)
		}
	}
}

func foldHint(count int, ascii bool) string {
	mark, key := "…", "Ctrl+O"
	if ascii {
		mark, key = "...", "ctrl+o"
	}
	noun := "lines"
	if count == 1 {
		noun = "line"
	}
	return mark + " (" + strconv.Itoa(count) + " more " + noun + ", " + key + " to expand)"
}

// splitLines splits like Rust str::lines.
func splitLines(text string) []string {
	if text == "" {
		return nil
	}
	lines := strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	for i := range lines {
		if i < len(lines)-1 || strings.HasSuffix(text, "\n") {
			lines[i] = strings.TrimSuffix(lines[i], "\r")
		}
	}
	return lines
}

func displayText(line string) string {
	return strings.ReplaceAll(Sanitize(line), "\t", "    ")
}

// attachments adds the image captions. Thumbnails come with the graphics port.
func (r *blockRenderer) attachments(images []string) {
	for i, label := range images[:min(len(images), maxAttachments)] {
		name := path.Base(label)
		if name == "." || name == ".." || name == "/" {
			name = label
		}
		r.thumbnail(label)
		r.push(PlainViewLine("[Image "+strconv.Itoa(i+1)+"] "+displayText(name), r.options.Theme.Style(TokenMuted)), tcell.StyleDefault)
	}
}

// thumbnail adds the image rows. A narrow block gets the caption only.
func (r *blockRenderer) thumbnail(label string) bool {
	theme := r.options.Theme
	store := r.options.Images
	if store == nil || r.contentWidth() < 12 || !store.native && (theme.ASCII || theme.Mode == ColorNone) {
		return false
	}
	image := store.thumbnail(r.options.place, label, min(r.contentWidth(), thumbnailColumns), thumbnailRows, r.out.Background)
	if image == nil || len(image.lines) == 0 {
		return false
	}
	if image.rgba != nil {
		r.out.Images = append(r.out.Images, sectionImage{len(r.out.Lines), NativeImage{
			Key:   label + ":" + strconv.Itoa(image.width) + "x" + strconv.Itoa(image.height),
			Area:  Rect{2, 0, ViewLineWidth(image.lines[0]), len(image.lines)},
			Width: image.width, Height: image.height, RGBA: image.rgba,
		}})
	}
	for _, line := range image.lines {
		r.push(line, tcell.StyleDefault)
		// The block background must not replace the lower pixels.
		row := r.out.Lines[len(r.out.Lines)-1]
		for index, span := range line {
			if span.Text == "▀" {
				row[index+2].Style = span.Style
			}
		}
	}
	return true
}

// RenderSection lays out one section as guttered rows.
func RenderSection(section Section, options RenderOptions) RenderOutput {
	options.Width = max(1, options.Width)
	if options.place.workspace == "" {
		options.place.workspace = options.Workspace
	}
	theme := options.Theme
	out := RenderOutput{Background: theme.Color(blockBackground(section.Kind))}
	r := &blockRenderer{kind: section.Kind, options: options, out: &out, rows: math.MaxInt}
	// A tool card shows its image with the output instead.
	if section.Kind != KindUser && section.Kind != KindTool {
		r.attachments(section.Images)
	}
	switch section.Kind {
	case KindExec:
		// Shell output is literal text, not Markdown or a diff.
		for _, line := range splitLines(section.Text) {
			r.pushWrapped(wrapCells(PlainViewLine(displayText(line), theme.Style(TokenOrange)), r.contentWidth()), tcell.StyleDefault)
		}
		return out
	case KindTimer:
		r.push(PlainViewLine("[request-timer]", theme.Style(TokenPink)), tcell.StyleDefault)
		r.push(PlainViewLine(strings.ReplaceAll(Sanitize(section.Text), "\n", ""), theme.Style(TokenViolet)), tcell.StyleDefault)
		return out
	}
	// Blank separators at either end are not content.
	lines := splitLines(strings.Trim(section.Text, "\r\n"))
	for i := range lines {
		lines[i] = strings.TrimRightFunc(displayText(lines[i]), unicode.IsSpace)
	}
	bodyTotal := 0
	skip := section.Kind == KindTool || section.Kind == KindError || section.Kind == KindSkill
	for i, line := range lines {
		if (!skip || i != 0) && strings.TrimSpace(line) != "" {
			bodyTotal++
		}
	}
	folded := !options.Expanded && section.Collapsible()
	if folded {
		r.rows = collapsedBodyRows
	}
	header := r.header(lines, folded)
	out.HeaderRows = header.rows
	r.body(lines, header, folded)
	// A screenshot is part of the output, so a folded card shows it too.
	if section.Kind == KindTool {
		for _, label := range section.Images {
			if !r.thumbnail(label) {
				caption := "[Screenshot preview unavailable] " + displayText(path.Base(label))
				r.pushWrapped(wrapCells(PlainViewLine(caption, theme.Style(TokenMuted)), r.contentWidth()), tcell.StyleDefault)
			}
		}
	}
	if folded {
		hidden := header.hidden + max(0, bodyTotal-r.shown)
		if hidden > 0 || r.truncated {
			if r.truncated {
				hidden = max(1, hidden)
			}
			ascii := theme.ASCII || theme.Mode == ColorNone
			r.pushWrapped(wrapCells(PlainViewLine(foldHint(hidden, ascii), theme.Style(TokenMuted)), r.contentWidth()), tcell.StyleDefault)
		}
	}
	// User attachments sit below the prompt, so the bottom view shows them.
	if section.Kind == KindUser {
		r.attachments(section.Images)
	}
	out.Lines = append(out.Lines, ViewLine{})
	return out
}
