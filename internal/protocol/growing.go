package protocol

import "strings"

// GrowingText appends to a string in amortized constant time. A plain += copies
// all earlier text for each stream delta. The zero value is ready.
type GrowingText struct{ builder *strings.Builder }

// Append returns current followed by more. current is normally the last result.
// Any other string starts a new buffer. Earlier results never change.
func (g *GrowingText) Append(current, more string) string {
	if g.builder == nil || g.builder.String() != current {
		g.builder = &strings.Builder{}
		g.builder.WriteString(current)
	}
	g.builder.WriteString(more)
	return g.builder.String()
}
