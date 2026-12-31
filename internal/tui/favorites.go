package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"

	"github.com/VBenevides/spore/internal/protocol"
)

// toggleFavorite marks or unmarks the page on screen.
func (a *app) toggleFavorite() {
	s := a.state
	page := s.pager()
	session := s.Session()
	switch {
	case page.FavoritePending:
		a.note("Wait for the pending display request.")
		return
	case page.Detached || page.Session != nil:
		a.note("Detached pages cannot be favorited; open a prompt page first.")
		return
	case session == "":
		a.note("Session is not ready.")
		return
	case page.PromptID == nil:
		a.note("No confirmed page is selected.")
		return
	}
	update := protocol.FavoriteUpdate{Session: session, PromptID: *page.PromptID, Favorite: !page.Favorite}
	page.FavoritePending = true
	sent := a.request(protocol.SetFavoriteCommand{FavoriteUpdate: update}, func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		page := s.pager()
		page.FavoritePending = false
		if failure != "" {
			a.note(failure)
			return
		}
		// A reply from an earlier session must not edit this view.
		if stringValue(value["session_id"]) != update.Session || s.Session() != update.Session {
			return
		}
		var saved protocol.Page
		if json.Unmarshal(value["page"], &saved) != nil || saved.PromptID != update.PromptID || saved.Favorite != update.Favorite {
			a.note("Invalid favorite confirmation; saved state is unknown.")
			return
		}
		if page.PromptID != nil && *page.PromptID == update.PromptID {
			page.Favorite = update.Favorite
		}
		if current, ok := snapshotObject(s.Snapshot["page"]); ok && snapshotUint(current["prompt_id"]) == update.PromptID {
			current["favorite"] = jsonOf(update.Favorite)
			s.setSnapshotField("page", jsonOf(current))
		}
		if update.Favorite {
			a.note("Favorite saved.")
		} else {
			a.note("Favorite removed.")
		}
	})
	if !sent {
		page.FavoritePending = false
		return
	}
	a.note("Saving favorite...")
}
