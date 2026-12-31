package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func TestFavoriteToggleConfirmsThePage(t *testing.T) {
	a, sender := readyApp(t)
	a.historyRead = true
	a.press(tcell.KeyCtrlS, tcell.ModCtrl)
	if len(sender.commands) != 0 || !strings.Contains(a.text(), "No confirmed page") {
		t.Fatal(sender.commands)
	}
	id := uint64(4)
	a.state.pager().PromptID = &id
	a.press(tcell.KeyCtrlS, tcell.ModCtrl)
	command, ok := sender.last().(protocol.SetFavoriteCommand)
	if !ok || command.PromptID != 4 || !command.Favorite || command.Session != "s1" {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyCtrlS, tcell.ModCtrl)
	if len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"session_id":"s1","page":{"prompt_id":4,"index":0,"favorite":true}}`)
	if !a.state.pager().Favorite || !strings.Contains(a.text(), "Favorite saved.") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyLeft, tcell.ModAlt|tcell.ModCtrl)
	if read, ok := sender.last().(protocol.ReadFavoriteCommand); !ok || read.Direction != -1 || *read.PromptID != 4 {
		t.Fatal(sender.commands)
	}
}
