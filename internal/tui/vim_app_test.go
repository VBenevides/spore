package tui

import (
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

// Esc leaves an edit mode before it can count toward turn cancellation.
func TestVimEscapeLeavesEditModesBeforeCancellation(t *testing.T) {
	a, sender := testApp(t)
	a.vim = &Vim{}
	turn := "turn"
	a.state.ActiveTurn, a.state.Busy = &turn, true
	a.press(tcell.KeyEscape, 0)
	for _, mode := range []string{"i", "v"} {
		a.typeText(mode)
		a.press(tcell.KeyEscape, 0)
		a.press(tcell.KeyEscape, 0)
		if a.vim.Mode() != VimNormal {
			t.Fatal(mode, a.vim.Mode())
		}
		for _, command := range sender.commands {
			if _, ok := command.(protocol.CancelCommand); ok {
				t.Fatal("mode change cancelled the turn", mode)
			}
		}
		// A new key resets the first Esc of the guard.
		a.typeText("l")
	}
}

func TestVimHistoryRecallKeepsCompletionClosed(t *testing.T) {
	a, _ := testApp(t)
	a.editor.LoadHistory([]string{"older prompt", "/goal"})
	a.vim = &Vim{}
	a.press(tcell.KeyUp, 0)
	if a.editor.Text() != "/goal" || a.completion.IsOpen() {
		t.Fatal(a.editor.Text(), a.completion.IsOpen())
	}
	a.typeText("i ")
	if !a.completion.IsOpen() {
		t.Fatal("typing did not open completion", a.editor.Text())
	}
}

func TestVimRepeatCountStaysBounded(t *testing.T) {
	for _, test := range []struct {
		text, first, second string
		runes               int
	}{{"a", "yy", "9999p", 19_999}, {strings.Repeat("abcdefghij", 500), "x", "9999.", 0}} {
		vim, editor := vimSetup(test.text)
		vimKeys(vim, editor, test.first)
		started := time.Now()
		vimKeys(vim, editor, test.second)
		got := editor.Text()
		if time.Since(started) > time.Second || utf8.RuneCountInString(got) != test.runes || strings.Trim(got, "a\n") != "" {
			t.Fatal(test.second, utf8.RuneCountInString(got), time.Since(started))
		}
	}
}
