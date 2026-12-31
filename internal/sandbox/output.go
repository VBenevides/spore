package sandbox

import (
	"bytes"
	"fmt"
	"strings"
	"unicode/utf8"
)

const (
	headLines      = 40
	tailBytes      = 2 * 1024
	maxEscapeBytes = 4096
)

// lossyUTF8 replaces each invalid sequence with one U+FFFD, as Rust does.
func lossyUTF8(data []byte) string {
	if utf8.Valid(data) {
		return string(data)
	}
	var out strings.Builder
	for len(data) > 0 {
		r, size := utf8.DecodeRune(data)
		if r != utf8.RuneError || size > 1 {
			out.Write(data[:size])
			data = data[size:]
			continue
		}
		// The longest prefix of a valid sequence becomes one mark.
		for size = 1; size < len(data) && !utf8.FullRune(data[:size+1]); size++ {
		}
		out.WriteRune(utf8.RuneError)
		data = data[size:]
	}
	return out.String()
}

// headTail keeps the first lines and the last bytes of a stream.
type headTail struct {
	head, tail             []byte
	headCount              int
	headBudget, tailBudget int
	headEnd                int
	headDone               bool
}

func newHeadTail(visibleLimit int) *headTail {
	tail := min(tailBytes, visibleLimit/2)
	return &headTail{headBudget: visibleLimit - tail, tailBudget: tail}
}

func (h *headTail) push(chunk []byte, start int) {
	if h.headDone {
		h.tail = pushTail(h.tail, chunk, h.tailBudget)
		return
	}
	taken := 0
	for index, b := range chunk {
		if len(h.head)+index+1 > h.headBudget {
			break
		}
		taken = index + 1
		if b == '\n' {
			h.headCount++
			if h.headCount >= headLines {
				break
			}
		}
	}
	h.head = append(h.head, chunk[:taken]...)
	if taken < len(chunk) {
		h.tail = pushTail(h.tail, chunk[taken:], h.tailBudget)
	}
	if len(h.head) >= h.headBudget || h.headCount >= headLines {
		h.headDone = true
		h.headEnd = start + taken
	}
}

func (h *headTail) finish(total int) (string, bool) {
	headEnd := total
	if h.headDone {
		headEnd = h.headEnd
	}
	if total-headEnd <= len(h.tail) {
		return cleanOutput(append(h.head, h.tail...)), false
	}
	h.head = h.head[:bytes.LastIndexByte(h.head, '\n')+1]
	lines := bytes.Count(h.head, []byte("\n"))
	head, tail := cleanOutput(h.head), cleanOutput(h.tail)
	first := fmt.Sprintf("%d bytes", len(h.head))
	if lines >= headLines {
		first = fmt.Sprintf("%d lines", headLines)
	}
	return fmt.Sprintf("%s\n[output truncated: first %s / last %d bytes]\n%s", head, first, len(tail), tail), true
}

func pushTail(tail, data []byte, budget int) []byte {
	if budget == 0 {
		return tail
	}
	if len(data) >= budget {
		return append(tail[:0], data[len(data)-budget:]...)
	}
	if over := len(tail) + len(data) - budget; over > 0 {
		tail = tail[:copy(tail, tail[over:])]
	}
	return append(tail, data...)
}

// skipEscape returns the index after the escape sequence at start. It reports
// false for a sequence that the data cuts.
func skipEscape(data []byte, start int) (int, bool) {
	index := start + 1
	if index >= len(data) {
		return 0, false
	}
	switch data[index] {
	case '[':
		for index++; index < len(data) && index-start < maxEscapeBytes; {
			b := data[index]
			index++
			if b >= 0x40 && b <= 0x7e {
				break
			}
		}
		return index, true
	case ']', 'P', '^', '_':
		for index++; index < len(data) && index-start < maxEscapeBytes; index++ {
			if data[index] == 0x07 {
				return index + 1, true
			}
			if data[index] == 0x1b && index+1 < len(data) && data[index+1] == '\\' {
				return index + 2, true
			}
		}
		return index, true
	case '(', ')', '*', '+', '#':
		return min(index+2, len(data)), true
	}
	return index + 1, true
}

// cleanOutput removes escape sequences and keeps the last redraw of a line.
func cleanOutput(data []byte) string {
	out := make([]byte, 0, len(data))
	lineStart := 0
	for index := 0; index < len(data); {
		switch b := data[index]; b {
		case 0x1b:
			next, ok := skipEscape(data, index)
			if !ok {
				return lossyUTF8(out)
			}
			index = next
		case '\r':
			index++
			if index < len(data) && data[index] == '\n' {
				index++
				out = append(out, '\n')
				lineStart = len(out)
			} else {
				out = out[:lineStart]
			}
		default:
			out = append(out, b)
			index++
			if b == '\n' {
				lineStart = len(out)
			}
		}
	}
	return lossyUTF8(out)
}
