package tui

import (
	"encoding/json/v2"
	"fmt"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func (s *ClientState) pager() *Pager {
	if s.Pages == nil {
		s.Pages = NewPager()
	}
	return s.Pages
}
func (s *ClientState) submittedPage() {
	p := s.pager()
	p.PromptID = nil
	p.Text = nil
	p.Index = nil
	p.Detached = false
	p.Session = nil
	p.ViewDetached = nil
	p.Origin = nil
	p.Sections = nil
	p.Offset = 0
	p.NextOffset = nil
	p.FollowLatest = true
	p.Scroll = 0
}
func (s *ClientState) snapshotPages() {
	p := s.pager()
	total := optionalPageUint(s.Snapshot["page_count"])
	if total == nil {
		return
	}
	p.MainTotal = uint(*total)
	if p.Session == nil {
		p.Total = uint(*total)
		if p.FollowLatest {
			var page protocol.Page
			raw := s.Snapshot["page"]
			if raw.Kind() == '{' && json.Unmarshal(raw, &page) == nil {
				p.Confirm(page, uint(*total))
			}
		}
	}
}
func (s *ClientState) pageState(page protocol.Page, total uint, now time.Time) {
	p := s.pager()
	if page.Detached {
		p.Designate(page, total)
		s.saveDetachedPages()
		if p.DetachedTarget() != nil {
			p.ReadDetached = true
			if label := p.LatestDetachedLabel(); label != nil {
				s.Note(fmt.Sprintf("Side question: Page %d/%d - Detached [%d].", label.Current, label.Total, label.Ordinal), now)
			}
		}
		return
	}
	p.MainTotal = total
	if p.Session == nil {
		s.setSnapshotField("page_count", total)
		s.setSnapshotField("page", page)
		p.Total = total
		if p.FollowLatest {
			p.Confirm(page, total)
			s.AttachLiveExecs()
			s.AttachLiveCommands()
		}
	}
}
func (s *ClientState) sideEvent(turn string, kind protocol.EventKind, now time.Time) (bool, *TurnOutcome) {
	p := s.pager()
	switch k := kind.(type) {
	case protocol.TurnStartedEvent:
		return true, nil
	case protocol.TextDeltaEvent:
		p.StreamDelta(turn, k.Text, false)
		return true, nil
	case protocol.ReasoningDeltaEvent:
		p.StreamDelta(turn, k.Text, true)
		return true, nil
	case protocol.ResponseDiscardedEvent:
		p.DiscardStream(turn, k.TextBytes, k.ReasoningBytes)
		return true, nil
	case protocol.PageStateEvent:
		s.pageState(k.Page, k.Total, now)
		return true, nil
	case protocol.TurnFinishedEvent:
		text := k.Text
		if k.Status == "failed" && strings.TrimSpace(text) == "" {
			text = "Interaction failed without a diagnostic from the server."
		}
		p.FinishStream(turn, text)
		if sameTurn(s.DetachedTurn, turn) {
			s.DetachedTurn = nil
		}
		s.SideTurn = nil
		if k.Status != "completed" && text != "" {
			s.Note("Side question failed: "+text, now)
		}
		return true, &TurnOutcome{turn, text, k.Status, false}
	default:
		return false, nil
	}
}
