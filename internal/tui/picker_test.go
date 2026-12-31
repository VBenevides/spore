package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const sessionList = `"result":{"sessions":[
 {"id":"s1","current":true,"preview":"here","pages":1,"messages":2},
 {"id":"old","preview":"fix the build","last_message_local":"today"},
 {"id":"other","preview":"docs"}]}`

func TestSessionMenuSearchesAndResumes(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/resume")
	if a.picker == nil || !strings.Contains(a.text(), "Please wait") {
		t.Fatal(a.text())
	}
	a.respond(t, sender, sessionList)
	// The first session that is not current starts selected.
	if screen := a.text(); !strings.Contains(screen, "2/3 | Resume session") || !strings.Contains(screen, "fix the build") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyDown, 0)
	if choice, _ := a.picker.choice(); choice.command != (protocol.ResumeCommand{Session: "s1"}) {
		t.Fatal("selection did not wrap", choice)
	}
	a.typeText("/build")
	if len(a.picker.visible()) != 1 || a.editor.Text() != "" {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEsc, 0)
	if a.picker == nil || len(a.picker.visible()) != 3 {
		t.Fatal("first Escape must only leave the search")
	}
	a.typeText("/docs")
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.ResumeCommand{Session: "other"}) || a.picker != nil {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"session":"other"}`)
	// The snapshot of the other session replaces the transcript.
	if note := a.state.CommandNoteText; note == nil || *note != "Resumed session: other" {
		t.Fatal(a.text())
	}
	if strings.Contains(a.text(), "$ /resume") {
		t.Fatal(a.text())
	}
}

func TestSessionTrashNeedsConfirmation(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/resume")
	a.respond(t, sender, sessionList)
	a.typeText("x")
	if screen := a.text(); !strings.Contains(screen, "Move session 'old' to trash") {
		t.Fatal(screen)
	}
	a.typeText("n")
	if a.confirm != nil || len(sender.commands) != 1 || a.picker == nil {
		t.Fatal("cancel sent a request", sender.commands)
	}
	a.typeText("xy")
	command, ok := sender.last().(protocol.DeleteSessionCommand)
	if !ok || command.Session != "s1" || command.Target == nil || *command.Target != "old" {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"trashed":"old"}`)
	if len(a.picker.items) != 2 || !strings.Contains(a.text(), "moved to trash") {
		t.Fatal(a.picker.items, a.text())
	}
}

func TestClosedMenuIgnoresLateReply(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/resume")
	a.press(tcell.KeyEsc, 0)
	a.respond(t, sender, sessionList)
	if a.picker != nil {
		t.Fatal("a late reply reopened the menu")
	}
}

func TestModelTreeAndRewindMenus(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/model")
	a.respond(t, sender, `"result":{"models":[{"id":"a","provider":"p"},{"id":"b","provider":"p","current":true}]}`)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.SelectModelCommand{Provider: "p", Model: "b"}) {
		t.Fatal(sender.commands)
	}
	tree := `"result":{"current":"s1","branches":[{"session":"s1","current":true},{"session":"b2"}],
	 "pages":[{"page":1,"preview":"one"},{"page":2,"preview":"two","current":true}]}`
	a.enter("/tree")
	a.respond(t, sender, tree)
	if len(a.picker.items) != 4 {
		t.Fatal(a.picker.items)
	}
	before := len(sender.commands)
	a.press(tcell.KeyEnter, 0)
	if a.picker != nil || len(sender.commands) != before {
		t.Fatal("the current branch must only close the menu")
	}
	a.enter("/rewind")
	a.respond(t, sender, tree)
	a.press(tcell.KeyUp, 0)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.RewindSessionCommand{Session: "s1", Page: 1}) {
		t.Fatal(sender.commands)
	}
	a.enter("/session trash")
	a.respond(t, sender, `"result":{"sessions":[{"id":"gone","deleted_at":1}]}`)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.RestoreSessionCommand{Session: "gone"}) {
		t.Fatal(sender.commands)
	}
}
