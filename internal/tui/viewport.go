package tui

import (
	"math"
	"slices"
	"strings"

	"github.com/gdamore/tcell/v2"
)

// Block geometry is cached apart from rendered output, so a warm frame reads
// the metadata of all blocks and paints only the visible blocks.

const (
	renderCacheBytes   = 16 << 20
	layoutCacheEntries = 4096
)

type themeKey struct {
	mode   ColorMode
	ascii  bool
	colors [tokenCount]tcell.Color
}

func newThemeKey(theme Theme) themeKey {
	key := themeKey{mode: theme.Mode, ascii: theme.ASCII}
	for token := range tokenCount {
		key.colors[token] = theme.Color(Token(token))
	}
	return key
}

type renderKey struct {
	content   uint64
	width     int
	expanded  bool
	workspace string
	theme     themeKey
	// images changes when a thumbnail of the block finishes its decode.
	images uint64
	place  imagePlace
}

type blockLayout struct {
	key                  renderKey
	starts               []int
	rows, backgroundRows int
	pass                 uint64
}

type renderedBlock struct {
	key    renderKey
	output RenderOutput
	bytes  int
}

type renderCache struct {
	layouts  map[string]*blockLayout
	rendered map[string]*renderedBlock
	bytes    int
	pass     uint64
}

func outputBytes(out RenderOutput) int {
	bytes := 0
	for _, line := range out.Lines {
		bytes += 24
		for _, span := range line {
			bytes += 48 + len(span.Text)
		}
	}
	return bytes
}

func (b *Blocks) render(block Block, key renderKey, theme Theme) RenderOutput {
	cache := &b.cache
	if cached := cache.rendered[block.ID]; cached != nil {
		if cached.key == key {
			return cached.output
		}
		cache.bytes -= cached.bytes
		delete(cache.rendered, block.ID)
	}
	output := RenderSection(block.Section, RenderOptions{Width: key.width, Expanded: key.expanded, Theme: theme, Workspace: key.workspace, Images: b.images, place: key.place})
	bytes := outputBytes(output)
	if bytes > renderCacheBytes {
		return output
	}
	for id, old := range cache.rendered {
		if cache.bytes+bytes <= renderCacheBytes && len(cache.rendered) < MaxBlockOverrides/2 {
			break
		}
		cache.bytes -= old.bytes
		delete(cache.rendered, id)
	}
	if cache.rendered == nil {
		cache.rendered = map[string]*renderedBlock{}
	}
	cache.rendered[block.ID] = &renderedBlock{key, output, bytes}
	cache.bytes += bytes
	return output
}

func (b *Blocks) layout(block Block, key renderKey, theme Theme) *blockLayout {
	cache := &b.cache
	if cached := cache.layouts[block.ID]; cached != nil && cached.key == key {
		cached.pass = cache.pass
		return cached
	}
	output := b.render(block, key, theme)
	starts, rows := wrappedStarts(output.Lines, key.width)
	layout := &blockLayout{key: key, starts: starts, rows: rows, backgroundRows: rows, pass: cache.pass}
	if n := len(output.Lines); n > 0 && ViewLineWidth(output.Lines[n-1]) == 0 {
		layout.backgroundRows = starts[n-1]
	}
	if cache.layouts == nil {
		cache.layouts = map[string]*blockLayout{}
	}
	cache.layouts[block.ID] = layout
	return layout
}

// transcriptContent is the block list and geometry of one view.
type transcriptContent struct {
	blocks  []Block
	keys    []renderKey
	layouts []*blockLayout
	width   int
	rows    int
}

func (s *ClientState) layoutTranscript(width int, theme Theme) transcriptContent {
	content := transcriptContent{blocks: s.sectionBlocks(), width: min(max(width, 1), MaxContentWidth)}
	workspace := stringValue(s.Snapshot["workspace"])
	themed := newThemeKey(theme)
	cache := &s.Blocks.cache
	cache.pass++
	for _, block := range content.blocks {
		key := renderKey{
			content: block.Content, width: content.width, workspace: workspace, theme: themed,
			expanded: s.Blocks.Expanded(block.ID, s.Preferences.ToolDetails),
		}
		if s.Images != nil && (len(block.Section.Images) > 0 ||
			block.Section.Kind == KindAssistant && strings.Contains(block.Section.Text, "![")) {
			key.images, key.place = s.Images.generation, s.imagePlace()
		}
		s.Blocks.images = s.Images
		layout := s.Blocks.layout(block, key, theme)
		content.keys = append(content.keys, key)
		content.layouts = append(content.layouts, layout)
		content.rows += layout.rows
	}
	// Keep every block of the latest view, or each frame renders all again.
	if len(cache.layouts) > layoutCacheEntries {
		for id, layout := range cache.layouts {
			if layout.pass != cache.pass {
				delete(cache.layouts, id)
			}
		}
	}
	return content
}

func overlapsRect(a, b Rect) bool {
	return a.X < b.X+b.Width && b.X < a.X+a.Width && a.Y < b.Y+b.Height && b.Y < a.Y+a.Height
}

// greetingPrefix returns the rows above the first block, and the native image
// area when the greeting uses it.
func (s *ClientState) greetingPrefix(area Rect, width int, native, alternate, atTop bool, panels []Rect, theme Theme) ([]ViewLine, *Rect) {
	if !s.pageSelected() && len(s.View.Entries) == 0 || !GreetingFirstPage(s) {
		return nil, nil
	}
	if native && !alternate {
		if rect := TranscriptNativeWithTheme(area, s, true, atTop, theme); rect != nil {
			covered := false
			for _, panel := range panels {
				covered = covered || overlapsRect(*rect, panel)
			}
			if !covered {
				return TranscriptNativeLines(s, width, NativeTextIndent), rect
			}
		}
	}
	return TranscriptLines(s, width), nil
}

func (s *ClientState) transcriptPrefix(content transcriptContent, area Rect, native, alternate, atTop bool, panels []Rect, theme Theme) ([]ViewLine, *Rect) {
	lines, image := s.greetingPrefix(area, content.width, native, alternate, atTop, panels, theme)
	if len(content.blocks) == 0 {
		lines = append(lines, PlainViewLine("What would you like to work on?", theme.Style(TokenMuted)))
	}
	var rows []ViewLine
	for _, line := range lines {
		rows = append(rows, WordWrapLine(line, content.width)...)
	}
	return rows, image
}

// visibleRows returns the visual rows [first, end) of the transcript. The
// visit function gets each visible block with its first absolute row.
func (s *ClientState) visibleRows(content transcriptContent, prefix []ViewLine, first, end int, theme Theme,
	visit func(index, top int, output RenderOutput)) []ViewLine {
	rows := make([]ViewLine, max(0, end-first))
	for row := first; row < min(end, len(prefix)); row++ {
		rows[row-first] = prefix[row]
	}
	top := len(prefix)
	for index, block := range content.blocks {
		layout := content.layouts[index]
		if top+layout.rows > first && top < end {
			output := s.Blocks.render(block, content.keys[index], theme)
			for i, line := range output.Lines {
				// Only lines of the window pay for wrapping.
				next := layout.rows
				if i+1 < len(layout.starts) {
					next = layout.starts[i+1]
				}
				if top+next <= first || top+layout.starts[i] >= end {
					continue
				}
				for j, part := range WordWrapLine(line, content.width) {
					if row := top + layout.starts[i] + j; row >= first && row < end {
						rows[row-first] = part
					}
				}
			}
			visit(index, top, output)
		}
		top += layout.rows
	}
	return rows
}

// drawPatched draws a row and keeps the cell colors that a span leaves unset.
func (c Canvas) drawPatched(x, y, width int, line ViewLine) {
	right := x + width
	for _, cell := range styledCells(line) {
		if cell.width == 0 {
			continue
		}
		if x+cell.width > right {
			return
		}
		c.patch(x, y, cell.symbol, cell.style)
		x += cell.width
	}
}

// patch writes one grapheme and keeps the cell colors that the style leaves
// unset.
func (c Canvas) patch(x, y int, symbol string, style tcell.Style) {
	foreground, background, attributes := style.Decompose()
	if foreground == tcell.ColorDefault || background == tcell.ColorDefault {
		_, under, _ := c.Screen.Get(x, y)
		underForeground, underBackground, _ := under.Decompose()
		if foreground == tcell.ColorDefault {
			foreground = underForeground
		}
		if background == tcell.ColorDefault {
			background = underBackground
		}
	}
	c.Screen.Put(x, y, symbol, c.fit(style.Foreground(foreground).Background(background).Attributes(attributes)))
}

func (c Canvas) fillBackground(area Rect, color tcell.Color) {
	area = area.Intersect(c.Bounds())
	for y := area.Y; y < area.Y+area.Height; y++ {
		for x := area.X; x < area.X+area.Width; x++ {
			text, style, width := c.Screen.Get(x, y)
			c.Screen.Put(x, y, text, style.Background(color))
			x += max(0, width-1)
		}
	}
}

// TranscriptFrame selects how one frame shows the transcript.
type TranscriptFrame struct {
	Area       Rect
	Panels     []Rect
	Native     bool
	Alternate  bool
	ScrollBack uint16
}

// DrawTranscript paints the visible transcript on a cleared canvas and records
// hit targets. It
// returns the native greeting image area, if the frame reserves one.
func (s *ClientState) DrawTranscript(canvas Canvas, frame TranscriptFrame, theme Theme) *Rect {
	area := frame.Area
	content := s.layoutTranscript(area.Width, theme)
	page := s.pageSelected()
	requested := int(s.TranscriptScroll)
	if page {
		requested = int(s.pager().Scroll)
	}
	requested = max(requested, int(frame.ScrollBack))
	rawBottom := min(max(0, content.rows-area.Height), math.MaxUint16)
	atTop := rawBottom-requested <= 0
	prefix, image := s.transcriptPrefix(content, area, frame.Native, frame.Alternate, atTop, frame.Panels, theme)
	bottom := min(max(0, len(prefix)+content.rows-area.Height), math.MaxUint16)
	// Rows found in this frame must not move a reader for one frame.
	if !page && s.TranscriptScroll != 0 && s.TranscriptAnchor != nil {
		requested = min(requested+max(0, bottom-int(s.TranscriptMaxScroll)), math.MaxUint16)
	}
	if page {
		s.PageMaxScroll = uint16(bottom)
	} else {
		s.TranscriptMaxScroll = uint16(bottom)
	}
	scroll := max(0, bottom-requested)
	if image != nil {
		scroll = 0
	}
	transcript := ContentRect(area)
	s.TranscriptArea = &transcript
	s.TranscriptViewRows = scroll
	s.TranscriptNative = frame.Native
	s.TranscriptAlternate = frame.Alternate

	end := scroll + transcript.Height
	var hits []BlockHit
	s.LinkHits, s.NativeImages = nil, nil
	if image != nil {
		s.NativeImages = []NativeImage{{Key: greetingImageKey, Area: *image, Width: 144, Height: 140, RGBA: greetingKittyPixels}}
	}
	// Paint the backgrounds first. The rows keep them where a span has none.
	top := len(prefix)
	for index, block := range content.blocks {
		layout := content.layouts[index]
		if top+layout.rows > scroll && top < end {
			y := transcript.Y + max(0, top-scroll)
			height := max(0, min(top+layout.backgroundRows, end)-max(top, scroll))
			canvas.fillBackground(Rect{transcript.X, y, content.width, height}, theme.Color(blockBackground(block.Section.Kind)))
			if block.Section.Collapsible() {
				expanded := content.keys[index].expanded
				if top >= scroll {
					hits = append(hits, BlockHit{block.ID, Rect{transcript.X, y, transcript.Width, 1}, expanded})
				}
				if height > 0 {
					hits = append(hits, BlockHit{block.ID, Rect{transcript.X, y, 1, height}, expanded})
				}
			}
		}
		top += layout.rows
	}
	rows := s.visibleRows(content, prefix, scroll, end, theme, func(index, top int, output RenderOutput) {
		starts := content.layouts[index].starts
		for _, placed := range output.Images {
			if placed.Line >= len(starts) {
				continue
			}
			picture := placed.Image
			absolute := top + starts[placed.Line]
			if absolute < scroll || absolute+picture.Area.Height > end || picture.Area.X+picture.Area.Width > transcript.Width {
				continue
			}
			picture.Area.X, picture.Area.Y = transcript.X+picture.Area.X, transcript.Y+absolute-scroll
			if image != nil && overlapsRect(picture.Area, *image) ||
				slices.ContainsFunc(frame.Panels, func(panel Rect) bool { return overlapsRect(picture.Area, panel) }) {
				continue
			}
			s.NativeImages = append(s.NativeImages, picture)
		}
		for _, link := range output.Links {
			if link.Line >= len(starts) {
				continue
			}
			absolute := top + starts[link.Line]
			if absolute < scroll || absolute >= end || link.Column >= transcript.Width {
				continue
			}
			rect := Rect{transcript.X + link.Column, transcript.Y + absolute - scroll, min(link.Width, transcript.Width-link.Column), 1}
			covered := false
			for _, panel := range frame.Panels {
				covered = covered || overlapsRect(rect, panel)
			}
			if !covered {
				s.LinkHits = append(s.LinkHits, LinkHit{rect, link.Target})
			}
		}
	})
	for row, line := range rows {
		canvas.drawPatched(transcript.X, transcript.Y+row, transcript.Width, line)
	}
	s.Blocks.SetHits(hits)
	return image
}

// Wraps records the copy rows that wrapping split apart.
type Wraps struct {
	// Lines are rows that continue on the next row, with their text columns.
	Lines map[int]int
	// Tables are wrapped table rows by first row, with the cells of each row.
	Tables map[int][][][2]int
}

// ContentRows returns the rows first..last of the transcript, including rows
// outside the window, so that a copy reads the same rows as the frame shows.
func (s *ClientState) ContentRows(first, last int) ([]ViewLine, Wraps, bool) {
	wraps := Wraps{map[int]int{}, map[int][][][2]int{}}
	if s.TranscriptArea == nil || s.TranscriptArea.Width <= 0 || s.TranscriptArea.Height <= 0 || first < 0 {
		return nil, wraps, false
	}
	area := *s.TranscriptArea
	theme := CurrentTheme(s.Preferences.Colors)
	content := s.layoutTranscript(area.Width, theme)
	prefix, _ := s.transcriptPrefix(content, area, s.TranscriptNative, s.TranscriptAlternate, true, nil, theme)
	end := min(last, len(prefix)+content.rows-1) + 1
	end = min(end, first+math.MaxUint16)
	rows := s.visibleRows(content, prefix, first, end, theme, func(index, top int, output RenderOutput) {
		layout := content.layouts[index]
		for _, line := range output.Joins {
			// The row above the continuation holds the wrapped text.
			if row := top + layout.starts[line] - 1; row >= first && row < end {
				wraps.Lines[row-first] = min(ViewLineWidth(output.Lines[line-1]), area.Width)
			}
		}
		for _, table := range output.TableRows {
			row := top + layout.starts[table.Line]
			skipped := max(0, first-row)
			// A table too wide for the view wraps again. Its cells no longer apply.
			next := layout.rows
			if after := table.Line + len(table.Cells); after < len(layout.starts) {
				next = layout.starts[after]
			}
			count := min(len(table.Cells), end-row) - skipped
			if count > 0 && next-layout.starts[table.Line] == len(table.Cells) {
				wraps.Tables[row+skipped-first] = table.Cells[skipped : skipped+count]
			}
		}
	})
	return rows, wraps, true
}
