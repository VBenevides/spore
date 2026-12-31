package tui

import (
	"github.com/gdamore/tcell/v2"
	"github.com/rivo/uniseg"
)

// frameBuffer holds one frame while draw builds it. A draw clears the area and
// paints it again. tcell sends each cell that changed even for a moment, so
// that work must not reach the screen. Only cells that differ are copied, and
// the terminal receives the changes and not the whole screen.
//
// Only Show writes to the screen, so it compares with its own record of the
// cells that it sent. A locked read of each screen cell costs more.
type frameBuffer struct {
	tcell.Screen
	cells         []frameCell
	sent          []sentCell
	width, height int
	colors        int
}

// frameCell is a cell of tcell.CellBuffer without its change tracking.
type frameCell struct {
	text  string
	style tcell.Style
	width int
}

// sentCell is what the screen holds. The zero value matches no frame cell.
type sentCell struct {
	text  string
	style tcell.Style
}

// invalidate drops the record. A resize can blank cells of the screen.
func (f *frameBuffer) invalidate() { clear(f.sent) }

func (f *frameBuffer) begin(screen tcell.Screen) {
	f.Screen, f.colors = screen, screen.Colors()
	f.resize(screen.Size())
}

func (f *frameBuffer) resize(width, height int) {
	if width == f.width && height == f.height {
		return
	}
	cells := make([]frameCell, width*height)
	for y := range min(height, f.height) {
		copy(cells[y*width:(y+1)*width], f.cells[y*f.width:(y+1)*f.width])
	}
	f.cells, f.width, f.height = cells, width, height
	f.sent = make([]sentCell, width*height)
}

func (f *frameBuffer) cell(x, y int) *frameCell {
	if x < 0 || y < 0 || x >= f.width || y >= f.height {
		return nil
	}
	return &f.cells[y*f.width+x]
}

func (f *frameBuffer) Colors() int { return f.colors }

// Put is CellBuffer.Put. A printable ASCII character that no other rune can
// join needs no segmentation, and most cells are of this kind.
func (f *frameBuffer) Put(x, y int, text string, style tcell.Style) (string, int) {
	cell := f.cell(x, y)
	if cell == nil {
		return text, 0
	}
	var cluster string
	width := 0
	if len(text) > 0 && text[0] >= ' ' && text[0] < 0x7f && (len(text) == 1 || text[1] < 0x80) {
		cluster, text, width = text[:1], text[1:], 1
	} else {
		for state := -1; width == 0 && text != ""; {
			var part string
			part, text, width, state = uniseg.FirstGraphemeClusterInString(text, state)
			cluster += part
			if part == "" {
				break
			}
		}
	}
	foreground, background, _ := style.Decompose()
	if foreground == tcell.ColorNone {
		current, _, _ := cell.style.Decompose()
		style = style.Foreground(current)
	}
	if background == tcell.ColorNone {
		_, current, _ := cell.style.Decompose()
		style = style.Background(current)
	}
	*cell = frameCell{cluster, style, width}
	return text, width
}

func (f *frameBuffer) Get(x, y int) (string, tcell.Style, int) {
	cell := f.cell(x, y)
	if cell == nil {
		return "", tcell.Style{}, 0
	}
	if cell.width == 0 || cell.text == "" {
		return " ", cell.style, 1
	}
	return cell.text, cell.style, cell.width
}

func (f *frameBuffer) GetContent(x, y int) (rune, []rune, tcell.Style, int) {
	text, style, width := f.Get(x, y)
	var primary rune
	var combining []rune
	for i, r := range text {
		if i == 0 {
			primary = r
		} else {
			combining = append(combining, r)
		}
	}
	return primary, combining, style, width
}

func (f *frameBuffer) SetContent(x, y int, primary rune, combining []rune, style tcell.Style) {
	f.Put(x, y, string(append([]rune{primary}, combining...)), style)
}

// Show copies the changed cells and shows the screen.
func (f *frameBuffer) Show() {
	for i := range f.cells {
		cell := &f.cells[i]
		text := cell.text
		if cell.width == 0 || text == "" {
			text = " "
		}
		if sent := &f.sent[i]; sent.text != text || sent.style != cell.style {
			*sent = sentCell{text, cell.style}
			f.Screen.Put(i%f.width, i/f.width, text, cell.style)
		}
	}
	f.Screen.Show()
}
