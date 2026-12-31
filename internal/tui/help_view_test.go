package tui

import (
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func TestHelpScrollsAndSearches(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/help")
	screen := a.text()
	if !strings.Contains(screen, "Help · / find") || !strings.Contains(screen, "NAME") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnd, 0)
	if a.help.scroll != a.help.bottom || a.help.bottom == 0 {
		t.Fatal(a.help)
	}
	a.press(tcell.KeyHome, 0)
	a.typeText("/synopsis")
	if screen := a.text(); !strings.Contains(screen, "Help · /synopsis") || !strings.Contains(screen, "SYNOPSIS") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	first := a.help.match
	a.typeText("n")
	a.typeText("N")
	if a.help.match != first {
		t.Fatal("previous did not undo next", first, a.help.match)
	}
	a.press(tcell.KeyEsc, 0)
	if a.help == nil || a.help.query != "" {
		t.Fatal("first Escape must clear the search")
	}
	a.press(tcell.KeyEsc, 0)
	if a.help != nil || len(sender.commands) != 0 || a.editor.Text() != "" {
		t.Fatal("help did not own the keys")
	}
}

func TestFsReplacesDraftAndClearEmptiesIt(t *testing.T) {
	a, _ := readyApp(t)
	a.enter("/fs my file.txt")
	if a.editor.Text() != `"my file.txt"` {
		t.Fatal(a.editor.Text())
	}
	a.enter("/clear")
	if a.editor.Text() != "" {
		t.Fatal(a.editor.Text())
	}
}
