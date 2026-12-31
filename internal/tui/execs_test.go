package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestExecsOriginOwnershipAndBounds(t *testing.T) {
	var s ClientState
	now := time.Now()
	if e := s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"main","page_count":3,"page":{"index":2,"prompt_id":3,"archived":false}}}`), now); e != nil {
		t.Fatal(e)
	}
	// A durable page selected before shell submission owns the block even when
	// the reader moves to another page before ExecStarted arrives.
	s.Busy = false
	if e := s.LoadPage(jsontext.Value(`{"index":0,"offset":0,"total":3,"text":"old"}`), false, nil); e != nil {
		t.Fatal(e)
	}
	s.SubmitExec("echo one")
	if e := s.LoadPage(jsontext.Value(`{"index":1,"offset":0,"total":3,"text":"next"}`), false, nil); e != nil {
		t.Fatal(e)
	}
	s.StartExec("id", "echo one")
	if len(s.Execs) != 1 || s.Execs[0].Page == nil || s.Execs[0].Page.Index != 0 {
		t.Fatal("origin page lost", s.Execs)
	}
	s.FinishExec("id", "hello \x1b[31mred", false)
	if strings.ContainsRune(s.Execs[0].Text, '\x1b') || !strings.Contains(s.Execs[0].Text, "· completed\nhello [31mred") {
		t.Fatal("exec output", s.Execs[0].Text)
	}
	s.StartExec("id2", "bad")
	s.FinishExec("id2", "failed", true)
	if !strings.Contains(s.Execs[1].Text, "· failed\nfailed") {
		t.Fatal("failed exec", s.Execs[1].Text)
	}
	// Events without pending origins use the current view, and old blocks drop.
	for i := range MaxExecBlocks + 3 {
		s.StartExec("bulk"+string(rune('a'+i%26)), "cmd")
	}
	if len(s.Execs) != MaxExecBlocks {
		t.Fatal("exec bound", len(s.Execs))
	}
	if got := s.viewExecs(); len(got) != MaxExecBlocks {
		t.Fatal("page blocks", len(got))
	} else {
		for _, block := range got {
			if block.Page == nil || block.Page.Index != 1 {
				t.Fatal("page1 block leaked", block)
			}
		}
	}
	// A later live submission never inherits blocks of an earlier submission.
	s.Submitted("next", nil)
	if got := len(s.viewExecs()); got != 0 {
		t.Fatal("live blocks leaked across submission", got)
	}
}

func TestExecLiveAttachmentAndInsertion(t *testing.T) {
	var s ClientState
	now := time.Now()
	if e := s.AcceptResult(jsontext.Value(`{"version":1,"state":{"session":"main","page_count":1,"page":{"index":0,"prompt_id":1,"archived":false}}}`), now); e != nil {
		t.Fatal(e)
	}
	s.Submitted("prompt", nil)
	s.SubmitExec("echo")
	s.StartExec("id", "echo")
	if s.Execs[0].Page != nil || len(s.viewExecs()) != 1 {
		t.Fatal("live ownership")
	}
	// The server saves the answer as page 0; the live block joins it.
	s.Pages.FollowLatest = true
	s.pageState(protocol.Page{Index: 0, PromptID: 1}, 1, now)
	s.AttachLiveExecs()
	if s.Execs[0].Page == nil || s.Execs[0].Page.Index != 0 || len(s.PendingExecOrigins) != 0 {
		t.Fatal("saved page attachment", s.Execs, s.PendingExecOrigins)
	}
	// Insertion uses the anchor content and falls back to the recorded position.
	blocks := []Block{{ID: "a", Content: 7}, {ID: "b", Content: 8}}
	execs := []ExecBlock{
		{ID: "e1", Text: "first", Anchor: 7, After: 0},
		{ID: "e2", Text: "second", Anchor: 99, After: 1},
	}
	seen := map[string]int{}
	InsertExecs(&blocks, execs, seen)
	if len(blocks) != 4 || blocks[1].ID != "exec:e1" || blocks[2].ID != "exec:e2" || blocks[3].ID != "b" {
		t.Fatal(blocks)
	}
	InsertExecs(&blocks, []ExecBlock{{ID: "e1", Text: "again", Anchor: 7, After: 0}}, seen)
	if len(blocks) != 5 || blocks[1].ID != "exec:e1:1" || blocks[2].ID != "exec:e1" {
		t.Fatal("duplicate exec ids", blocks)
	}
}
