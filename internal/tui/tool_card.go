package tui

import (
	"strings"

	"github.com/VBenevides/spore/internal/protocol"
)

// collapsedInputRows bounds the input line of a folded tool card.
const collapsedInputRows = 2

// toolInput draws the input line of a folded card. It reports false for any
// other line.
func (r *blockRenderer) toolInput(line string) bool {
	if r.kind != KindTool && r.kind != KindError || !strings.HasPrefix(line, protocol.InputLabel) {
		return false
	}
	rows, truncated := r.rows, r.truncated
	r.rows, r.truncated = collapsedInputRows, false
	r.plain(line, false)
	r.rows, r.truncated = rows, truncated || r.truncated
	return true
}
