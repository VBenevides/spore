package server

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestServerHistoryAndFavorites(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[{"reply":{"text":"first answer"}},{"reply":{"text":"second answer"}}]`)
	next := 0
	ask := func(command protocol.Command) map[string]any {
		next++
		id := string(rune('a' + next))
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
		var result map[string]any
		for {
			frame := readTestFrame(t, output)
			if frame["id"] == id {
				if frame["error"] != nil {
					return map[string]any{"error": frame["error"]}
				}
				result, _ = frame["result"].(map[string]any)
				if _, prompt := command.(protocol.PromptCommand); !prompt {
					return result
				}
			}
			if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
				return result
			}
		}
	}
	state := ask(protocol.InitializeCommand{Version: 1})["state"].(map[string]any)
	ask(protocol.PromptCommand{Text: "one"})
	ask(protocol.PromptCommand{Text: "two"})
	session := state["session"].(string)

	page := ask(protocol.ReadInteractionCommand{})
	if page["total"] != 2.0 || page["index"] != 1.0 || !strings.Contains(page["text"].(string), "second answer") {
		t.Fatalf("latest page: %v", page)
	}
	page = ask(protocol.ReadInteractionCommand{Direction: -1})
	if page["index"] != 0.0 || page["next"] != 1.0 || !strings.Contains(page["text"].(string), "first answer") {
		t.Fatalf("previous page: %v", page)
	}
	if ask(protocol.ReadFavoriteCommand{Session: session, Direction: 1})["error"] == nil {
		t.Fatal("found a favorite in a session without one")
	}
	prompt := uint64(page["prompt_id"].(float64))
	marked := ask(protocol.SetFavoriteCommand{FavoriteUpdate: protocol.FavoriteUpdate{Session: session, PromptID: prompt, Favorite: true}})
	if marked["page"].(map[string]any)["favorite"] != true {
		t.Fatalf("mark: %v", marked)
	}
	found := ask(protocol.ReadFavoriteCommand{Session: session, Direction: 1})
	if found["index"] != 0.0 || found["favorite"] != true {
		t.Fatalf("favorite: %v", found)
	}
}
