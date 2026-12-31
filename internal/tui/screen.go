package tui

import (
	"github.com/gdamore/tcell/v2"
)

// Rect is a cell rectangle. Negative extents are empty, never unsigned wraps.
type Rect struct{ X, Y, Width, Height int }

func (r Rect) Intersect(b Rect) Rect {
	x, y := max(r.X, b.X), max(r.Y, b.Y)
	right, bottom := min(r.X+max(0, r.Width), b.X+max(0, b.Width)), min(r.Y+max(0, r.Height), b.Y+max(0, b.Height))
	return Rect{x, y, max(0, right-x), max(0, bottom-y)}
}

// Canvas is the trusted cell output boundary. Model and tool text reaches a
// screen only as sanitized graphemes, never as terminal commands.
type Canvas struct{ Screen tcell.Screen }

func (c Canvas) Bounds() Rect { w, h := c.Screen.Size(); return Rect{0, 0, w, h} }
func (c Canvas) Clear(area Rect, style tcell.Style) {
	area = area.Intersect(c.Bounds())
	for y := area.Y; y < area.Y+area.Height; y++ {
		for x := area.X; x < area.X+area.Width; x++ {
			c.Screen.Put(x, y, " ", style)
		}
	}
}

// Line draws at most one row and never draws half a wide cluster. Offscreen
// rectangles are clipped; clusters cut by their left edge are omitted entirely.
func (c Canvas) Line(area Rect, text string, style tcell.Style) {
	if area.Width <= 0 || area.Height <= 0 {
		return
	}
	clipped := area.Intersect(c.Bounds())
	if clipped.Width == 0 || clipped.Height == 0 || area.Y < clipped.Y {
		return
	}
	style = c.fit(style)
	line := ClipLine(text, area.Width)
	g := newGraphemes(line)
	x := area.X
	for g.Next() {
		width := g.Width()
		if x >= clipped.X && x+width <= clipped.X+clipped.Width {
			c.Screen.Put(x, area.Y, g.Str(), style)
		}
		x += width
	}
}
