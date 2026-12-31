package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestClientPagesSideStreamOwnershipAndBound(t *testing.T) {
	for _, pageFirst := range []bool{false, true} {
		var s ClientState
		now := time.Now()
		if e := s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"main","page_count":4,"page":{"index":3,"prompt_id":4,"archived":false}}}`), now); e != nil {
			t.Fatal(e)
		}
		s.Submitted("question", nil)
		stateEvent(t, &s, "main-turn", protocol.TurnStartedEvent{}, now)
		s.pager().BeginDetached()
		page := protocol.PageStateEvent{Page: protocol.Page{Index: 0, PromptID: 1, Detached: true}, Total: 1}
		if pageFirst {
			stateEvent(t, &s, "side-turn", page, now)
		}
		if e := s.BeginSideTurn("side-session", "side-turn"); e != nil {
			t.Fatal(e)
		}
		if !pageFirst {
			stateEvent(t, &s, "side-turn", page, now)
		}
		if target := s.Pages.DetachedTarget(); target == nil || target.Session != "side-session" || target.Index != 0 {
			t.Fatal(pageFirst, target)
		}
		stateEvent(t, &s, "side-turn", protocol.TextDeltaEvent{Text: strings.Repeat("猫", detachedStreamBytes)}, now)
		stateEvent(t, &s, "side-turn", protocol.ReasoningDeltaEvent{Text: strings.Repeat("🐈", detachedStreamBytes)}, now)
		if len(s.Pages.Live.Text) > detachedStreamBytes || len(s.Pages.Live.Reasoning) > detachedStreamBytes || len(s.View.Entries) != 2 {
			t.Fatal("unbounded side stream or leaked primary entries")
		}
		if !s.Busy || !sameTurn(s.ActiveTurn, "main-turn") {
			t.Fatal("side output stole primary ownership")
		}
		side := "side-session"
		if e := s.LoadPage(jsontext.Value(`{"index":0,"offset":0,"total":1,"text":"saved"}`), false, &side); e != nil {
			t.Fatal(e)
		}
		if s.Pages.MainTotal != 4 {
			t.Fatal("side read changed main totals")
		}
		stateEvent(t, &s, "side-turn", protocol.TurnFinishedEvent{Text: "final side", Status: "completed"}, now)
		if s.Pages.Live == nil || !s.Pages.Live.Finished || !s.Busy {
			t.Fatal("lost bounded final tail or main turn")
		}
		if e := s.LoadPage(jsontext.Value(`{"index":0,"offset":0,"total":1,"text":"saved","blocks":[{"kind":"assistant","text":"final side"}]}`), false, &side); e != nil || s.Pages.Live != nil {
			t.Fatal(e, "tail not acknowledged")
		}
		if e := s.AcceptResult(jsontext.Value(`{"session":"replacement","page_count":0}`), now); e != nil {
			t.Fatal(e)
		}
		if len(s.Pages.DetachedPages) != 0 || s.Pages.Live != nil {
			t.Fatal("session switch retained detached registry")
		}
	}
}
