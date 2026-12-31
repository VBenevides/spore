package tui

import (
	"encoding/json/jsontext"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const MaxDetachedPages = 64
const detachedStreamBytes = 1 << 20

type DetachedPage struct {
	Session     string `json:"session"`
	Index       *uint  `json:"index"`
	Total       uint   `json:"total"`
	Origin      uint   `json:"origin"`
	OriginTotal uint   `json:"origin_total"`
	Ordinal     uint   `json:"ordinal"`
}
type DetachedStream struct {
	Session, Turn, Text, Reasoning string
	Finished                       bool
	// text and reasoning hold the buffers of Text and Reasoning.
	text, reasoning protocol.GrowingText
}
type PagePosition struct{ Index, Total uint }
type PageTarget struct {
	Session string
	Index   uint
}
type PageLabel struct{ Current, Total, Ordinal uint }

// Pager owns one validated chunk and a bounded detached-page registry. Use
// NewPager: unlike Go's bool zero value, the default reader follows latest.
type Pager struct {
	Live                                 *DetachedStream
	Index                                *uint
	PromptID                             *uint64
	Total                                uint
	Favorite                             bool
	Archived                             *bool
	Detached                             bool
	DetachedPages                        []DetachedPage
	PendingDetached, PendingDetachedPage *PagePosition
	PendingDetachedSession, ViewDetached *string
	MainTotal                            uint
	ReadDetached                         bool
	Session                              *string
	Origin                               *uint
	FavoritePending, FollowLatest        bool
	Text                                 *string
	Sections                             []Section
	Offset                               uint
	NextOffset                           *uint64
	Scroll                               uint16
	TopPending                           bool
}

func NewPager() *Pager         { return &Pager{FollowLatest: true} }
func uintPointer(n uint) *uint { return &n }
func copyStringPointer(value *string) *string {
	if value == nil {
		return nil
	}
	text := *value
	return &text
}
func sameOptionalString(a, b *string) bool {
	return a == nil && b == nil || a != nil && b != nil && *a == *b
}
func saturatingNext(n uint) uint {
	if n == ^uint(0) {
		return n
	}
	return n + 1
}
func (p *Pager) BeginStream(session, turn string) {
	p.Live = &DetachedStream{Session: session, Turn: turn}
}
func boundedStreamAppend(growing *protocol.GrowingText, target, text string) string {
	end := min(len(text), max(0, detachedStreamBytes-len(target)))
	for end > 0 && end < len(text) && !utf8.RuneStart(text[end]) {
		end--
	}
	if target == "" {
		return strings.Clone(text[:end])
	}
	return growing.Append(target, text[:end])
}
func (p *Pager) StreamDelta(turn, text string, reasoning bool) bool {
	if p.Live == nil || p.Live.Turn != turn {
		return false
	}
	if reasoning {
		p.Live.Reasoning = boundedStreamAppend(&p.Live.reasoning, p.Live.Reasoning, text)
	} else {
		p.Live.Text = boundedStreamAppend(&p.Live.text, p.Live.Text, text)
	}
	return true
}
func discardStreamTail(text string, count uint) string {
	keep := len(text) - int(min(count, uint(len(text))))
	for keep > 0 && keep < len(text) && !utf8.RuneStart(text[keep]) {
		keep--
	}
	return text[:keep]
}
func (p *Pager) DiscardStream(turn string, textBytes, reasoningBytes uint) {
	if p.Live != nil && p.Live.Turn == turn {
		p.Live.Text = discardStreamTail(p.Live.Text, textBytes)
		p.Live.Reasoning = discardStreamTail(p.Live.Reasoning, reasoningBytes)
	}
}
func (p *Pager) FinishStream(turn, text string) {
	if p.Live == nil || p.Live.Turn != turn {
		return
	}
	start := max(0, len(text)-detachedStreamBytes)
	for start < len(text) && !utf8.RuneStart(text[start]) {
		start++
	}
	p.Live.Text = strings.Clone(text[start:])
	p.Live.Finished = true
	if p.Session != nil && *p.Session == p.Live.Session {
		p.ReadDetached = true
	}
}
func (p *Pager) LiveSections() []Section {
	if p.Live == nil || p.Session == nil || *p.Session != p.Live.Session || p.NextOffset != nil {
		return nil
	}
	live := p.Live
	if !live.Finished && live.Text == "" && live.Reasoning == "" {
		return []Section{{Kind: "notice", Text: "Waiting for the detached model..."}}
	}
	var sections []Section
	if live.Reasoning != "" {
		sections = append(sections, Section{Kind: "thinking", Text: live.Reasoning})
	}
	if live.Text != "" {
		sections = append(sections, Section{Kind: "assistant", Text: live.Text})
	}
	return sections
}
func (p *Pager) Confirm(page protocol.Page, total uint) {
	p.Index = uintPointer(page.Index)
	id := page.PromptID
	p.PromptID = &id
	p.Total = total
	p.MainTotal = total
	p.Favorite = page.Favorite
	p.Archived = page.Archived
	p.Detached = page.Detached
}
func (p *Pager) MainPageTotal() uint {
	if p.Session == nil {
		return max(p.Total, p.MainTotal)
	}
	return p.MainTotal
}
func (p *Pager) BeginDetached() {
	origin := uint(0)
	if page := p.OriginPage(); page != nil {
		origin = *page
	}
	p.PendingDetached = &PagePosition{origin, p.MainPageTotal()}
	p.PendingDetachedPage = nil
}
func (p *Pager) ClearPendingDetached() {
	p.PendingDetached = nil
	p.PendingDetachedPage = nil
	p.PendingDetachedSession = nil
}
func (p *Pager) Detach(session string) {
	p.PendingDetachedSession = &session
	for i := range p.DetachedPages {
		entry := &p.DetachedPages[i]
		if entry.Session == session {
			p.PendingDetached = nil
			if entry.Index == nil && p.PendingDetachedPage != nil {
				entry.Index = uintPointer(p.PendingDetachedPage.Index)
				entry.Total = p.PendingDetachedPage.Total
				p.PendingDetachedPage = nil
			}
			return
		}
	}
	pendingPage := p.PendingDetachedPage
	p.PendingDetachedPage = nil
	origin, originTotal := uint(0), p.MainPageTotal()
	if page := p.OriginPage(); page != nil {
		origin = *page
	}
	if p.PendingDetached != nil {
		origin, originTotal = p.PendingDetached.Index, p.PendingDetached.Total
		p.PendingDetached = nil
	}
	ordinal := uint(1)
	for _, entry := range p.DetachedPages {
		if entry.Origin == origin {
			ordinal++
		}
	}
	entry := DetachedPage{Session: session, Origin: origin, OriginTotal: originTotal, Ordinal: ordinal}
	if pendingPage != nil {
		entry.Index = uintPointer(pendingPage.Index)
		entry.Total = pendingPage.Total
	}
	p.DetachedPages = append(p.DetachedPages, entry)
	if len(p.DetachedPages) > MaxDetachedPages {
		copy(p.DetachedPages, p.DetachedPages[1:])
		p.DetachedPages = p.DetachedPages[:MaxDetachedPages]
	}
}
func (p *Pager) Designate(page protocol.Page, total uint) {
	update := func(entry *DetachedPage) { entry.Index = uintPointer(page.Index); entry.Total = total }
	if session := p.PendingDetachedSession; session != nil {
		p.PendingDetachedSession = nil
		for i := range p.DetachedPages {
			if p.DetachedPages[i].Session == *session {
				update(&p.DetachedPages[i])
				return
			}
		}
	}
	for i := len(p.DetachedPages) - 1; i >= 0; i-- {
		if p.DetachedPages[i].Index == nil {
			update(&p.DetachedPages[i])
			return
		}
	}
	if p.ViewDetached != nil {
		for i := range p.DetachedPages {
			entry := &p.DetachedPages[i]
			if entry.Session == *p.ViewDetached && entry.Index == nil {
				update(entry)
				return
			}
		}
	}
	if len(p.DetachedPages) == 0 {
		p.PendingDetachedPage = &PagePosition{page.Index, total}
	}
}
func (p *Pager) activeDetachedEntry() *DetachedPage {
	if p.Live != nil {
		for i := range p.DetachedPages {
			entry := &p.DetachedPages[i]
			if entry.Session == p.Live.Session && entry.Index != nil {
				return entry
			}
		}
	}
	for i := len(p.DetachedPages) - 1; i >= 0; i-- {
		if p.DetachedPages[i].Index != nil {
			return &p.DetachedPages[i]
		}
	}
	return nil
}
func (p *Pager) DetachedTarget() *PageTarget {
	if entry := p.activeDetachedEntry(); entry != nil && entry.Index != nil {
		return &PageTarget{entry.Session, *entry.Index}
	}
	return nil
}
func (p *Pager) TakeDetachedRead() *PageTarget {
	if !p.ReadDetached {
		return nil
	}
	p.ReadDetached = false
	return p.DetachedTarget()
}
func (p *Pager) LatestDetachedLabel() *PageLabel {
	if entry := p.activeDetachedEntry(); entry != nil {
		total := max(p.MainTotal, entry.OriginTotal, saturatingNext(entry.Origin))
		return &PageLabel{min(saturatingNext(entry.Origin), total), total, entry.Ordinal}
	}
	return nil
}
func (p *Pager) ViewingDetachedEntry() *DetachedPage {
	if p.ViewDetached == nil {
		return nil
	}
	for i := range p.DetachedPages {
		if p.DetachedPages[i].Session == *p.ViewDetached {
			return &p.DetachedPages[i]
		}
	}
	return nil
}
func (p *Pager) DisplayPage() (uint, uint) {
	if entry := p.ViewingDetachedEntry(); entry != nil {
		total := max(p.MainTotal, entry.OriginTotal, saturatingNext(entry.Origin))
		return min(saturatingNext(entry.Origin), total), total
	}
	current := uint(0)
	if p.Index != nil && saturatingNext(*p.Index) <= p.Total {
		current = saturatingNext(*p.Index)
	}
	return current, p.Total
}
func (p *Pager) OriginPage() *uint {
	if entry := p.ViewingDetachedEntry(); entry != nil {
		return uintPointer(entry.Origin)
	}
	if p.Session != nil {
		return p.Origin
	}
	if p.Index != nil {
		return p.Index
	}
	if p.MainTotal > 0 {
		return uintPointer(p.MainTotal - 1)
	}
	if p.Total > 0 {
		return uintPointer(p.Total - 1)
	}
	return nil
}
func (p *Pager) NextDetachedTarget() *PageTarget {
	origin := p.OriginPage()
	if origin == nil {
		return nil
	}
	current := p.ViewingDetachedEntry()
	var best *DetachedPage
	for i := range p.DetachedPages {
		entry := &p.DetachedPages[i]
		if entry.Origin == *origin && entry.Index != nil && (current == nil || entry.Ordinal > current.Ordinal) && (best == nil || entry.Ordinal < best.Ordinal) {
			best = entry
		}
	}
	if best == nil {
		return nil
	}
	return &PageTarget{best.Session, *best.Index}
}
func (p *Pager) PreviousDetachedTarget() *PageTarget {
	current := p.ViewingDetachedEntry()
	if current == nil {
		return nil
	}
	var best *DetachedPage
	for i := range p.DetachedPages {
		entry := &p.DetachedPages[i]
		if entry.Origin == current.Origin && entry.Index != nil && entry.Ordinal < current.Ordinal && (best == nil || entry.Ordinal > best.Ordinal) {
			best = entry
		}
	}
	if best == nil {
		return nil
	}
	return &PageTarget{best.Session, *best.Index}
}
func (p *Pager) AtLastPage() bool {
	return p.Session == nil && p.Total > 0 && p.Index != nil && saturatingNext(*p.Index) >= p.Total
}
func (p *Pager) LoadFrom(raw jsontext.Value, followLatest bool, session *string) error {
	chunk, e := DecodePageChunk(raw)
	if e != nil {
		return e
	}
	var knownOrigin *uint
	if session != nil {
		for _, entry := range p.DetachedPages {
			if entry.Session == *session {
				knownOrigin = uintPointer(entry.Origin)
				break
			}
		}
	}
	same := p.Index != nil && *p.Index == chunk.Index && p.Offset == chunk.Offset && sameOptionalString(p.Session, session)
	if !same {
		p.Scroll = 0
	}
	if p.TopPending {
		p.Scroll = ^uint16(0)
		p.TopPending = false
	}
	if knownOrigin != nil {
		p.Origin = knownOrigin
	} else if session != nil {
		if p.Session == nil {
			if p.Index != nil {
				p.Origin = uintPointer(*p.Index)
			} else {
				p.Origin = nil
			}
		}
	} else {
		p.Origin = nil
	}
	p.ViewDetached = copyStringPointer(session)
	if session == nil && chunk.Total != nil {
		p.MainTotal = uint(*chunk.Total)
	}
	p.Session = copyStringPointer(session)
	p.Index = uintPointer(chunk.Index)
	p.PromptID = chunk.PromptID
	if chunk.Total != nil {
		p.Total = uint(*chunk.Total)
	}
	p.Favorite = chunk.Favorite
	p.Archived = chunk.Archived
	p.Detached = knownOrigin != nil || chunk.Detached
	p.Offset = chunk.Offset
	p.NextOffset = chunk.NextOffset
	if p.Live != nil && p.Live.Finished && p.Session != nil && *p.Session == p.Live.Session {
		acknowledged := p.Live.Text == ""
		for i := len(chunk.Sections) - 1; i >= 0 && !acknowledged; i-- {
			section := chunk.Sections[i]
			acknowledged = section.Kind == "assistant" && section.Text != "" && strings.HasSuffix(strings.TrimRight(p.Live.Text, "\n\r"), section.Text)
		}
		if acknowledged {
			p.Live = nil
		}
	}
	p.Sections = chunk.Sections
	text := chunk.Text
	p.Text = &text
	p.FollowLatest = followLatest
	if p.Session == nil && p.Index != nil && saturatingNext(*p.Index) == p.Total {
		p.FollowLatest = true
	}
	return nil
}
