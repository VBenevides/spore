package tui

import "unicode"

// vimTextObjectRange returns the scalar range of one bounded Vim text object.
func vimTextObjectRange(text []rune, cursor int, object rune, around bool, count int) (int, int, bool) {
	switch object {
	case 'w', 'W':
		return vimWordObjectRange(text, cursor, object == 'W', around, count)
	case '\'', '"', '`':
		if count == 1 {
			return vimQuoteRange(text, cursor, object, around)
		}
		return 0, 0, false
	case '(', ')', 'b':
		return vimPairRange(text, cursor, '(', ')', around, count)
	case '[', ']':
		return vimPairRange(text, cursor, '[', ']', around, count)
	case '{', '}', 'B':
		return vimPairRange(text, cursor, '{', '}', around, count)
	default:
		return 0, 0, false
	}
}

func vimWordKind(character rune, big bool) int {
	if big {
		if unicode.IsSpace(character) {
			return 0
		}
		return 1
	}
	return int(vimClass(character))
}

func vimRunEnd(text []rune, start int, kind func(rune) int) int {
	wanted := kind(text[start])
	end := start
	for end < len(text) && kind(text[end]) == wanted {
		end++
	}
	return end
}

func vimSkipSpace(text []rune, end int) int {
	for end < len(text) && unicode.IsSpace(text[end]) {
		end++
	}
	return end
}

func vimWordObjectRange(text []rune, cursor int, big, around bool, count int) (int, int, bool) {
	if cursor < 0 || cursor >= len(text) {
		return 0, 0, false
	}
	kind := func(character rune) int { return vimWordKind(character, big) }
	current := kind(text[cursor])
	start := cursor
	for start > 0 && kind(text[start-1]) == current {
		start--
	}
	end := vimRunEnd(text, cursor, kind)
	for i := 1; i < count; i++ {
		end = vimSkipSpace(text, end)
		if end == len(text) {
			break
		}
		end = vimRunEnd(text, end, kind)
	}
	if !around {
		return start, end, true
	}
	if current == 0 && end < len(text) {
		return start, vimRunEnd(text, end, kind), true
	}
	before := end
	end = vimSkipSpace(text, end)
	if end == before {
		for start > 0 && unicode.IsSpace(text[start-1]) {
			start--
		}
	}
	return start, end, true
}

func vimDelimited(start, end int, around bool) (int, int) {
	if around {
		return start, end + 1
	}
	return start + 1, end
}

// vimUnescaped walks characters with the reference backslash skipping rule.
func vimUnescaped(text []rune, start, end int, visit func(index int, character rune) bool) {
	escaped := false
	for index := start; index < end; index++ {
		character := text[index]
		skip := escaped || character == '\\'
		escaped = !escaped && character == '\\'
		if skip {
			continue
		}
		if !visit(index, character) {
			return
		}
	}
}

func vimQuoteRange(text []rune, cursor int, delimiter rune, around bool) (int, int, bool) {
	limit := cursor
	if limit > len(text) {
		limit = len(text)
	}
	if limit < 0 {
		limit = 0
	}
	lineStart := 0
	for index := limit - 1; index >= 0; index-- {
		if text[index] == '\n' {
			lineStart = index + 1
			break
		}
	}
	lineEnd := len(text)
	for index := max(0, cursor); index < len(text); index++ {
		if text[index] == '\n' {
			lineEnd = index
			break
		}
	}
	opening := -1
	startResult, endResult := 0, 0
	found := false
	vimUnescaped(text, lineStart, lineEnd, func(index int, character rune) bool {
		if character != delimiter {
			return true
		}
		if opening >= 0 {
			start := opening
			opening = -1
			if cursor <= index {
				startResult, endResult = vimDelimited(start, index, around)
				found = true
				return false
			}
		} else {
			opening = index
		}
		return true
	})
	if !found {
		return 0, 0, false
	}
	return startResult, endResult, true
}

func vimPairRange(text []rune, cursor int, opening, closing rune, around bool, count int) (int, int, bool) {
	var stack []int
	remaining := count
	foundStart, foundEnd := 0, 0
	ok := false
	vimUnescaped(text, 0, len(text), func(index int, character rune) bool {
		if character == opening {
			stack = append(stack, index)
		} else if character == closing && len(stack) > 0 {
			start := stack[len(stack)-1]
			stack = stack[:len(stack)-1]
			if start <= cursor && cursor <= index {
				if remaining > 0 {
					remaining--
				}
				if remaining == 0 {
					foundStart, foundEnd = vimDelimited(start, index, around)
					ok = true
					return false
				}
			}
		}
		return true
	})
	return foundStart, foundEnd, ok
}

func vimClass(character rune) uint8 {
	if unicode.IsSpace(character) {
		return 0
	}
	if editorWord(character) {
		return 1
	}
	return 2
}
