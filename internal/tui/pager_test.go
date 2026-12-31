package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestPagerDetachedOrderingAndRace(t *testing.T) {
	for _, pageFirst := range []bool{false, true} {
		p := NewPager()
		p.Confirm(protocol.Page{Index: 2, PromptID: 3}, 5)
		p.BeginDetached()
		page := protocol.Page{Index: 0, PromptID: 1, Detached: true}
		if pageFirst {
			p.Designate(page, 1)
		}
		p.Detach("side")
		if !pageFirst {
			p.Designate(page, 1)
		}
		if len(p.DetachedPages) != 1 || p.DetachedPages[0].Index == nil || *p.DetachedPages[0].Index != 0 || p.DetachedPages[0].Origin != 2 || p.DetachedPages[0].Ordinal != 1 {
			t.Fatal(pageFirst, p.DetachedPages)
		}
		p.BeginStream("side", "turn")
		p.ReadDetached = true
		target := p.TakeDetachedRead()
		if target == nil || target.Session != "side" || p.TakeDetachedRead() != nil {
			t.Fatal(target)
		}
		side := "side"
		if e := p.LoadFrom(jsontext.Value(`{"index":0,"offset":0,"text":"side","total":1}`), false, &side); e != nil {
			t.Fatal(e)
		}
		if current, total := p.DisplayPage(); current != 3 || total != 5 || p.MainTotal != 5 || !p.Detached || p.FollowLatest {
			t.Fatal(current, total, p)
		}
		p.BeginDetached()
		p.Detach("side")
		p.Designate(protocol.Page{Index: 1, Detached: true}, 2)
		if len(p.DetachedPages) != 1 || *p.DetachedPages[0].Index != 1 || p.DetachedPages[0].Ordinal != 1 {
			t.Fatal("continuation lost slot", p.DetachedPages)
		}
		p.BeginDetached()
		p.Detach("second")
		p.Designate(protocol.Page{Index: 0, Detached: true}, 1)
		if next := p.NextDetachedTarget(); next == nil || next.Session != "second" {
			t.Fatal(next)
		}
		p.ViewDetached = func() *string { s := "second"; return &s }()
		if previous := p.PreviousDetachedTarget(); previous == nil || previous.Session != "side" {
			t.Fatal(previous)
		}
	}
	p := NewPager()
	for i := 0; i < 100; i++ {
		p.BeginDetached()
		p.Detach(fmt.Sprint(i))
		p.Designate(protocol.Page{Index: 0}, 1)
	}
	if len(p.DetachedPages) != MaxDetachedPages || p.DetachedPages[0].Session != "36" {
		t.Fatal(len(p.DetachedPages))
	}
}
func TestPagerChunkAtomicityAndScroll(t *testing.T) {
	p := NewPager()
	raw := jsontext.Value(`{"index":1,"offset":0,"text":"page","total":2}`)
	if e := p.LoadFrom(raw, false, nil); e != nil {
		t.Fatal(e)
	}
	if !p.FollowLatest || !p.AtLastPage() {
		t.Fatal(p)
	}
	p.Scroll = 40
	if e := p.LoadFrom(raw, false, nil); e != nil || p.Scroll != 40 {
		t.Fatal(e, p.Scroll)
	}
	if e := p.LoadFrom(jsontext.Value(`{"index":99,"offset":0,"text":null}`), true, nil); e == nil || p.Index == nil || *p.Index != 1 || p.Scroll != 40 {
		t.Fatal("invalid chunk mutated reader")
	}
	p.TopPending = true
	if e := p.LoadFrom(jsontext.Value(`{"index":0,"offset":0,"text":"first","total":2}`), false, nil); e != nil || p.Scroll != ^uint16(0) || p.TopPending || p.FollowLatest {
		t.Fatal(e, p)
	}
}
func TestPagerBoundedStreamAndTailAcknowledgement(t *testing.T) {
	p := NewPager()
	p.BeginStream("side", "turn")
	session := "side"
	p.Session = &session
	if sections := p.LiveSections(); len(sections) != 1 || sections[0].Kind != "notice" {
		t.Fatal(sections)
	}
	if p.StreamDelta("other", "no", false) {
		t.Fatal("cross-turn stream")
	}
	p.StreamDelta("turn", strings.Repeat("🐈", detachedStreamBytes), false)
	p.StreamDelta("turn", strings.Repeat("猫", detachedStreamBytes), true)
	if len(p.Live.Text) > detachedStreamBytes || len(p.Live.Reasoning) > detachedStreamBytes || !utf8.ValidString(p.Live.Text) || !utf8.ValidString(p.Live.Reasoning) {
		t.Fatal("stream bounds")
	}
	p.DiscardStream("turn", 1, 1)
	if !utf8.ValidString(p.Live.Text) || !utf8.ValidString(p.Live.Reasoning) {
		t.Fatal("discard split UTF-8")
	}
	p.FinishStream("turn", strings.Repeat("猫", detachedStreamBytes)+"authoritative tail\n")
	if !p.Live.Finished || len(p.Live.Text) > detachedStreamBytes || !p.ReadDetached {
		t.Fatal("final tail")
	}
	if e := p.LoadFrom(jsontext.Value(`{"index":0,"offset":0,"text":"partial","blocks":[{"kind":"assistant","text":"not the tail"}]}`), false, &session); e != nil || p.Live == nil {
		t.Fatal("premature stream acknowledgement", e)
	}
	if e := p.LoadFrom(jsontext.Value(`{"index":0,"offset":0,"text":"saved","blocks":[{"kind":"assistant","text":"authoritative tail"}]}`), false, &session); e != nil || p.Live != nil {
		t.Fatal("saved tail did not retire stream", e)
	}
}
