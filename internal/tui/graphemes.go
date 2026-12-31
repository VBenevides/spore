package tui

import "github.com/rivo/uniseg"

// graphemeReader reads the grapheme clusters of a string and their widths.
// uniseg.Graphemes also finds word, sentence and line breaks, which a draw does
// not use.
type graphemeReader struct {
	rest, cluster string
	width, state  int
}

func newGraphemes(text string) graphemeReader { return graphemeReader{rest: text, state: -1} }

func (g *graphemeReader) Next() bool {
	text := g.rest
	if text == "" {
		return false
	}
	// A printable ASCII character before another one is a cluster of its own.
	if text[0] >= ' ' && text[0] < 0x7f && (len(text) == 1 || text[1] < 0x80) {
		g.cluster, g.rest, g.width, g.state = text[:1], text[1:], 1, -1
		return true
	}
	g.cluster, g.rest, g.width, g.state = uniseg.FirstGraphemeClusterInString(text, g.state)
	return true
}

func (g *graphemeReader) Str() string { return g.cluster }

func (g *graphemeReader) Width() int { return g.width }
