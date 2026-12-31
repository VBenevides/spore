package tui

import "strings"

// PlaceCaret chooses the closest scalar boundary to a composer cell. Prefix
// offsets share sanitized text, so hidden controls don't cause repeated copies
// or repeated layout of identical prefixes. Geometry never consumes escapes.
func (e *Editor) PlaceCaret(row, column, width int) {
	width = max(1, min(width, EditCapacity*4+1))
	row = max(0, min(row, EditCapacity*4+1))
	column = max(0, min(column, width))
	length := len(e.buffer)
	var clean strings.Builder
	ends := make([]int, 1, length+1)
	for _, c := range e.buffer {
		clean.WriteString(Sanitize(string(c)))
		ends = append(ends, clean.Len())
	}
	text := clean.String()
	positions := map[int]Caret{}
	caret := func(index int) Caret {
		end := ends[index]
		if p, ok := positions[end]; ok {
			return p
		}
		p := CaretPosition(text[:end], width)
		positions[end] = p
		return p
	}
	first := func(target int) int {
		if caret(length).Row < target {
			return length + 1
		}
		low, high := 0, length
		for low < high {
			middle := low + (high-low)/2
			if caret(middle).Row >= target {
				high = middle
			} else {
				low = middle + 1
			}
		}
		return low
	}
	start, end := first(max(0, row-1)), first(row+2)
	from, to := start, end
	if start >= end {
		if start > length {
			from, to = first(caret(length).Row), length+1
		} else {
			below := start
			if start > 0 {
				below = first(caret(start - 1).Row)
			}
			above := first(caret(start).Row + 1)
			from, to = below, max(above, start+1)
		}
	}
	bestDistance, bestIndex := ^uint64(0), 0
	for index := from; index <= min(to, length); index++ {
		p := caret(index)
		vertical := p.Row - row
		if vertical < 0 {
			vertical = -vertical
		}
		horizontal := p.Column - column
		if horizontal < 0 {
			horizontal = -horizontal
		}
		distance := uint64(vertical)*uint64(width+1) + uint64(horizontal)
		if distance < bestDistance {
			bestDistance, bestIndex = distance, index
			if distance == 0 {
				break
			}
		}
	}
	e.MoveTo(min(bestIndex, length), false)
}
