package server

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestFavoriteDuringATurn(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"first"}},{"reply":{"text":"held"},"delay_ms":2000}]`)
	config := server.app.Config()
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	session := server.app.SessionID()
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "one"}))
	nextEvent(t, output, "turn_finished")
	result(t, call(t, input, output, "2", protocol.PromptCommand{Text: "two"}))
	nextEvent(t, output, "page_state")
	records := func() string {
		t.Helper()
		live, err := harness.ReadLiveRecords(config.StateDir, session)
		if err != nil {
			t.Fatal(err)
		}
		return joined(live)
	}
	prompt := uint64(2)
	if page := result(t, call(t, input, output, "page", protocol.ReadInteractionCommand{Index: new(uint(0))})); page["prompt_id"] != nil {
		prompt = uint64(page["prompt_id"].(float64))
	}
	set := func(id, selected string, promptID uint64, favorite bool) map[string]any {
		return call(t, input, output, id, protocol.SetFavoriteCommand{FavoriteUpdate: protocol.FavoriteUpdate{
			Session: selected, PromptID: promptID, Favorite: favorite}})
	}
	count := func() int { return strings.Count(records(), `"type":"page_favorite"`) }
	for _, step := range []struct {
		id       string
		favorite bool
		saved    int
	}{{"set", true, 1}, {"again", true, 1}, {"clear", false, 2}} {
		page := result(t, set(step.id, session, prompt, step.favorite))["page"].(map[string]any)
		if page["favorite"] != step.favorite || count() != step.saved {
			t.Fatal(step.id, page, count())
		}
	}
	if set("unknown", session, prompt+100, true)["error"] == nil || set("stale", "another", prompt, true)["error"] == nil {
		t.Fatal("a bad favorite was accepted")
	}
	if finished := nextEvent(t, output, "turn_finished"); finished["status"] != "completed" {
		t.Fatal(finished)
	}
	// The journal stays valid and the turn adds its own records after the favorites.
	journal := records()
	if count() != 2 || strings.LastIndex(journal, `"type":"interaction_timing"`) < strings.LastIndex(journal, `"type":"page_favorite"`) {
		t.Fatal(journal)
	}
}
