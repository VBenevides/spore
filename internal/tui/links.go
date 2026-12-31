package tui

import (
	"os"
	"path/filepath"
	"strings"
)

// Markdown link targets are copy-only. No destination is opened or executed.

// InlineLink is a link label and its copy target before wrapping.
type InlineLink struct{ Text, Target string }

// RenderedLink is the cell range of a link on one wrapped row.
type RenderedLink struct {
	Line, Column, Width int
	Target              string
}

// LinkHit is a visible link area from the last frame.
type LinkHit struct {
	Rect   Rect
	Target string
}

// LinkTargetAt returns a copy target only for a visible link cell.
func (s *ClientState) LinkTargetAt(column, row int) (string, bool) {
	for _, hit := range s.LinkHits {
		r := hit.Rect
		if column >= r.X && column < r.X+r.Width && row >= r.Y && row < r.Y+r.Height {
			return hit.Target, true
		}
	}
	return "", false
}

// closingIndex finds the first unescaped, unbalanced close character.
func closingIndex(text string, open, closing rune) (int, bool) {
	depth, escaped := 0, false
	for index, ch := range text {
		switch {
		case escaped:
			escaped = false
		case ch == '\\':
			escaped = true
		case ch == open:
			depth++
		case ch == closing:
			if depth == 0 {
				return index, true
			}
			depth--
		}
	}
	return 0, false
}

// linkBounds finds the label end and destination length after an opening "[".
// Balanced brackets and parentheses keep names such as "report (2).md" whole.
func linkBounds(after string) (labelEnd, destinationLength int, ok bool) {
	labelEnd, ok = closingIndex(after, '[', ']')
	if !ok || !strings.HasPrefix(after[labelEnd:], "](") {
		return 0, 0, false
	}
	destinationLength, ok = closingIndex(after[labelEnd+2:], '(', ')')
	if !ok {
		return 0, 0, false
	}
	return labelEnd, destinationLength, true
}

func hasURIScheme(value string) bool {
	prefix, _, found := strings.Cut(value, ":")
	if !found || prefix == "" {
		return false
	}
	for index, c := range prefix {
		letter := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z'
		if !letter && (index == 0 || ((c < '0' || c > '9') && c != '+' && c != '-' && c != '.')) {
			return false
		}
	}
	return true
}

// linkDestination resolves a file destination by text only. The file need not
// exist. URI schemes and anchors stay unchanged. An empty workspace means the
// current directory.
func linkDestination(raw, workspace string) string {
	raw = strings.TrimRight(strings.TrimLeft(strings.TrimSpace(raw), "<"), ">")
	if raw == "" || strings.HasPrefix(raw, "#") || hasURIScheme(raw) {
		return raw
	}
	file, fragment, hasFragment := strings.Cut(raw, "#")
	if !filepath.IsAbs(file) {
		base := workspace
		if base == "" {
			var err error
			if base, err = os.Getwd(); err != nil {
				return raw
			}
		}
		file = base + "/" + file
	}
	target := filepath.Clean(file)
	if hasFragment {
		target += "#" + fragment
	}
	return target
}

// wrappedLinks maps link text through the character wrapping of section lines.
// It stores one range for each visible row. Columns include the two-cell indent.
func wrappedLinks(text string, links []InlineLink, width, firstLine int) []RenderedLink {
	width = max(1, width)
	var result []RenderedLink
	for _, link := range links {
		if link.Text == "" {
			continue
		}
		for start := 0; ; {
			found := strings.Index(text[start:], link.Text)
			if found < 0 {
				break
			}
			start += found
			result = append(result, wrapLinkOccurrence(text, link, start, width, firstLine)...)
			start += len(link.Text)
		}
	}
	return result
}

func wrapLinkOccurrence(text string, link InlineLink, start, width, row int) []RenderedLink {
	end := start + len(link.Text)
	column := 0
	var result []RenderedLink
	var hit *RenderedLink
	for index, ch := range text {
		cells := runeCellWidth(ch)
		if column > 0 && column+cells > width {
			if hit != nil {
				result = append(result, *hit)
				hit = nil
			}
			row++
			column = 0
		}
		if index >= start && index < end && cells > 0 {
			if hit == nil {
				hit = &RenderedLink{Line: row, Column: column + 2, Target: link.Target}
			}
			hit.Width += cells
		}
		column += cells
		if index >= end {
			break
		}
	}
	if hit != nil {
		result = append(result, *hit)
	}
	return result
}
