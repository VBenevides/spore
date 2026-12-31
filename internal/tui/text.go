package tui

import (
	"strings"
	"unicode"
)

// Sanitize removes terminal controls and bidirectional formatting from all
// untrusted display text. Like Rust, it retains line feeds and tabs for layout.
// Only trusted terminal code may emit actual escape sequences (e.g. graphics).
func Sanitize(text string) string {
	return strings.Map(func(r rune) rune {
		if unicode.IsControl(r) && r != '\n' && r != '\t' || r == 0x2028 || r == 0x2029 || r >= 0x202a && r <= 0x202e || r >= 0x2066 && r <= 0x2069 {
			return -1
		}
		return r
	}, text)
}

// ClipLine returns a sanitized single line, expanded to four-column tab stops
// and clipped at a grapheme boundary. It never splits a wide or joined glyph.
func ClipLine(text string, columns int) string {
	if columns <= 0 {
		return ""
	}
	text = Sanitize(text)
	var out strings.Builder
	cells := 0
	graphemes := newGraphemes(text)
	for graphemes.Next() {
		cluster := graphemes.Str()
		if cluster == "\n" {
			break
		}
		width := graphemes.Width()
		if cluster == "\t" {
			width = 4 - cells%4
			cluster = strings.Repeat(" ", width)
		}
		if width > columns-cells {
			break
		}
		// A leading zero-width cluster has no cell to attach to.
		if width == 0 && cells == 0 {
			continue
		}
		out.WriteString(cluster)
		cells += width
	}
	return out.String()
}

// DisplayWidth counts the columns of sanitized text, expanding tabs. Only the
// first line is measured. Bounded by the input, not by an arbitrary screen size.
func DisplayWidth(text string) int {
	if printableASCII(text) {
		return len(text) // one cell for each byte, and nothing to sanitize
	}
	width := 0
	g := newGraphemes(Sanitize(text))
	for g.Next() {
		if g.Str() == "\n" {
			break
		}
		if g.Str() == "\t" {
			width += 4 - width%4
		} else {
			width += g.Width()
		}
	}
	return width
}
