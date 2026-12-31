package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestTrailingCommandsRunAroundThePrompt(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("hello /clear")
	if len(sender.commands) != 0 || a.editor.Text() != "" {
		t.Fatal(sender.commands, a.editor.Text())
	}
	a.enter("review this /fs /tmp/a")
	if got := sender.last().(protocol.PromptCommand); got.Text != "review this\n/tmp/a" {
		t.Fatal(got.Text)
	}
}

func TestSoloCommandsRefuseAPrompt(t *testing.T) {
	for _, text := range []string{"fix it\n/new", "/goal fix /btw now", "/nope", "/"} {
		a, sender := readyApp(t)
		a.enter(text)
		if len(sender.commands) != 0 || a.editor.ExpandedText() != text || len(a.state.Notes) == 0 {
			t.Fatal(text, sender.commands, a.editor.Text())
		}
	}
}

func TestInlineCommandKeepsTheDraft(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("please //hotkeys explain")
	if len(sender.commands) != 0 || a.editor.Text() != "please explain" {
		t.Fatal(sender.commands, a.editor.Text())
	}
}

func TestDeferredPromptWaitsForItsDirective(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("go on\n/stats")
	if _, ok := sender.last().(protocol.StatsCommand); !ok || len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"error":{"message":"no stats"}`)
	if len(sender.commands) != 1 || a.editor.Text() != "go on" {
		t.Fatal(sender.commands, a.editor.Text())
	}
	a.editor.Clear()
	a.enter("go on\n/stats")
	a.respond(t, sender, `"result":{}`)
	if got, ok := sender.last().(protocol.PromptCommand); !ok || got.Text != "go on" {
		t.Fatal(sender.commands, strings.Join(a.state.Notes, "\n"))
	}
}
