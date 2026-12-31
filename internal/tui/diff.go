package tui

import "strings"

type diffOp int

const (
	diffSame diffOp = iota
	diffRemoved
	diffAdded
)

type diffPart struct {
	op   diffOp
	text string
}

type diffSegment struct {
	text  string
	token Token
}

type diffLine struct {
	prefix      string
	prefixToken Token
	segments    []diffSegment
}

// parseDiffLine splits a preview line into kind, marker with line number, and content.
func parseDiffLine(line string) (kind byte, prefix, text string, ok bool) {
	if line == "" || strings.HasPrefix(line, "--- ") || strings.HasPrefix(line, "+++ ") {
		return 0, "", "", false
	}
	kind = line[0]
	if kind != '-' && kind != '+' && kind != ' ' {
		return 0, "", "", false
	}
	rest := line[1:]
	if number, content, found := strings.Cut(rest, ": "); found && number != "" && strings.Trim(number, "0123456789") == "" {
		return kind, string(kind) + number + ": ", content, true
	}
	return kind, string(kind), rest, true
}

// diffTokens splits text into runs of word and non-word characters.
func diffTokens(text string) []string {
	var tokens []string
	start := 0
	word := false
	for index, c := range text {
		isWord := isAlphanumeric(c) || c == '_'
		if index > 0 && isWord != word {
			tokens = append(tokens, text[start:index])
			start = index
		}
		word = isWord
	}
	if text != "" {
		tokens = append(tokens, text[start:])
	}
	return tokens
}

// tokenDiff uses the longest common subsequence. Large inputs only trim the
// shared prefix and suffix, so the quadratic table is not built.
func tokenDiff(old, new string) []diffPart {
	a, b := diffTokens(old), diffTokens(new)
	var parts []diffPart
	add := func(op diffOp, tokens ...string) {
		for _, token := range tokens {
			parts = append(parts, diffPart{op, token})
		}
	}
	if len(b) > 0 && len(a) > 40_000/len(b) {
		prefix, suffix := 0, 0
		for prefix < len(a) && prefix < len(b) && a[prefix] == b[prefix] {
			prefix++
		}
		for suffix < len(a)-prefix && suffix < len(b)-prefix && a[len(a)-1-suffix] == b[len(b)-1-suffix] {
			suffix++
		}
		add(diffSame, a[:prefix]...)
		add(diffRemoved, a[prefix:len(a)-suffix]...)
		add(diffAdded, b[prefix:len(b)-suffix]...)
		add(diffSame, a[len(a)-suffix:]...)
		return parts
	}
	columns := len(b) + 1
	table := make([]uint32, (len(a)+1)*columns)
	for i := len(a) - 1; i >= 0; i-- {
		for j := len(b) - 1; j >= 0; j-- {
			if a[i] == b[j] {
				table[i*columns+j] = table[(i+1)*columns+j+1] + 1
			} else {
				table[i*columns+j] = max(table[(i+1)*columns+j], table[i*columns+j+1])
			}
		}
	}
	i, j := 0, 0
	for i < len(a) && j < len(b) {
		switch {
		case a[i] == b[j]:
			add(diffSame, a[i])
			i++
			j++
		case table[(i+1)*columns+j] >= table[i*columns+j+1]:
			add(diffRemoved, a[i])
			i++
		default:
			add(diffAdded, b[j])
			j++
		}
	}
	add(diffRemoved, a[i:]...)
	add(diffAdded, b[j:]...)
	return parts
}

func diffSegments(parts []diffPart, keep diffOp) []diffSegment {
	var out []diffSegment
	var text strings.Builder
	var token Token
	for _, part := range parts {
		if part.op != diffSame && part.op != keep {
			continue
		}
		next := TokenGrey
		switch part.op {
		case diffRemoved:
			next = TokenError
		case diffAdded:
			next = TokenMint
		}
		if token != next && text.Len() > 0 {
			out = append(out, diffSegment{text.String(), token})
			text.Reset()
		}
		token = next
		text.WriteString(part.text)
	}
	if text.Len() > 0 {
		out = append(out, diffSegment{text.String(), token})
	}
	return out
}

// diffHighlights pairs adjacent removed and added lines of an edit preview.
func diffHighlights(lines []string, start int) []*diffLine {
	out := make([]*diffLine, len(lines))
	type change struct {
		index        int
		prefix, text string
	}
	var removed, added []change
	flush := func() {
		pairs := min(len(removed), len(added))
		for i := range pairs {
			r, a := removed[i], added[i]
			parts := tokenDiff(r.text, a.text)
			out[r.index] = &diffLine{r.prefix, TokenError, diffSegments(parts, diffRemoved)}
			out[a.index] = &diffLine{a.prefix, TokenMint, diffSegments(parts, diffAdded)}
		}
		for _, r := range removed[pairs:] {
			out[r.index] = &diffLine{r.prefix, TokenError, []diffSegment{{r.text, TokenError}}}
		}
		for _, a := range added[pairs:] {
			out[a.index] = &diffLine{a.prefix, TokenMint, []diffSegment{{a.text, TokenMint}}}
		}
		removed, added = removed[:0], added[:0]
	}
	for offset := start; offset < len(lines); offset++ {
		kind, prefix, text, ok := parseDiffLine(lines[offset])
		switch {
		case ok && kind == '-':
			removed = append(removed, change{offset, prefix, text})
		case ok && kind == '+':
			added = append(added, change{offset, prefix, text})
		default:
			flush()
		}
	}
	flush()
	return out
}
