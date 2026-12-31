package sandbox

import (
	"strings"
	"unicode/utf8"
)

// shellPreview bounds the initial foreground capture, before tool reduction.
// Managed jobs retain their separate headTail allocation and line policy.
type shellPreview struct {
	head, tail []byte
	limit      int
}

func newShellPreview(limit int) *shellPreview { return &shellPreview{limit: limit} }

func (p *shellPreview) push(chunk []byte) {
	n := min(len(chunk), max(p.limit/3-len(p.head), 0))
	p.head = append(p.head, chunk[:n]...)
	p.tail = pushTail(p.tail, chunk, p.limit-p.limit/3)
}

func (p *shellPreview) finish(total int) (string, bool) {
	if total <= len(p.head)+len(p.tail) {
		prefix := max(total-len(p.tail), 0)
		all := cleanOutput(append(append([]byte(nil), p.head[:prefix]...), p.tail...))
		if len(all) <= p.limit && strings.Count(strings.TrimSuffix(all, "\n"), "\n") < 2000 {
			return all, false
		}
	}
	// A truncation marker shares the existing byte and line budgets.
	headBytes := p.head
	for len(headBytes) > 0 {
		r, size := utf8.DecodeLastRune(headBytes)
		if r != utf8.RuneError || size != 1 {
			break
		}
		headBytes = headBytes[:len(headBytes)-1]
	}
	tailBytes := p.tail
	for len(tailBytes) > 0 && tailBytes[0]&0xc0 == 0x80 {
		tailBytes = tailBytes[1:]
	}
	head, tail := cleanOutput(headBytes), cleanOutput(tailBytes)
	for index, count := 0, 0; index < len(head); index++ {
		if head[index] == '\n' {
			count++
		}
		if count == 666 {
			head = head[:index+1]
			break
		}
	}
	rest := strings.TrimSuffix(tail, "\n")
	from := 0
	for range 1332 {
		index := strings.LastIndexByte(rest, '\n')
		if index < 0 {
			from = 0
			break
		}
		from, rest = index+1, rest[:index]
	}
	tail = tail[from:]
	marker := "\n[output truncated: middle omitted; head-and-tail preview]\n"
	budget := max(p.limit-len(marker), 0)
	headLimit := min(len(head), budget/3)
	for headLimit > 0 && headLimit < len(head) && !utf8.RuneStart(head[headLimit]) {
		headLimit--
	}
	head = head[:headLimit]
	tail = lastBytes(tail, budget-len(head))
	return head + marker + tail, true
}
