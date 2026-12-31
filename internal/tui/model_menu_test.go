package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const modelsResult = `"result":{"models":[` +
	`{"provider":"openai","id":"gpt","configured":true,"context_window":128000,"cost":{"input":1,"output":2.5},"auth":"token=abc"},` +
	`{"provider":"codex","id":"spark","current":true,"configured":true,"catalog":true}]}`

func openModelApp(t *testing.T) (*app, *recordingSender) {
	t.Helper()
	a, sender := readyApp(t)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(110, 44)
	a.enter("/model")
	a.respond(t, sender, modelsResult)
	return a, sender
}

func TestModelMenuRailFiltersByProvider(t *testing.T) {
	a, _ := openModelApp(t)
	screen := a.text()
	for _, want := range []string{"2/2 · 2 models · All", "Subscription:", "API:", "● codex (1) [A]", "gpt · 128k · $1/2.50"} {
		if !strings.Contains(screen, want) {
			t.Fatal(want, screen)
		}
	}
	if strings.Contains(screen, "token=abc") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyLeft, 0)
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyDown, 0)
	if screen = a.text(); !strings.Contains(screen, "1 models · openai") || len(a.picker.visible()) != 1 {
		t.Fatal(screen)
	}
	a.typeText("/spa")
	if screen = a.text(); !strings.Contains(screen, "1 results · all providers") || !strings.Contains(screen, "codex · spark") {
		t.Fatal(screen)
	}
}

func TestModelMenuSetsFallbackAndRemovesSavedModels(t *testing.T) {
	a, sender := openModelApp(t)
	a.press(tcell.KeyCtrlF, tcell.ModCtrl)
	command, ok := sender.last().(protocol.SetFallbackCommand)
	if !ok || command.Route == nil || *command.Route != "codex/spark" {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"fallback":"codex/spark"}`)
	if !strings.Contains(a.text(), "fallback") || !strings.Contains(a.text(), "spark · ") {
		t.Fatal(a.text())
	}
	count := len(sender.commands)
	a.press(tcell.KeyUp, 0)
	a.typeText("d")
	if a.confirm != nil || len(sender.commands) != count {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyDown, 0)
	a.typeText("d")
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.RemoveModelCommand{Provider: "codex", Model: "spark"}) {
		t.Fatal(sender.commands)
	}
}

func TestModelMenuAddsKnownAndCustomModels(t *testing.T) {
	a, sender := openModelApp(t)
	a.typeText("+")
	if !strings.Contains(a.text(), "Add model · select Provider") {
		t.Fatal(a.text())
	}
	a.typeText("/Codex")
	a.press(tcell.KeyEnter, 0)
	if !strings.Contains(a.text(), "Type a custom model ID") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEnd, 0)
	a.press(tcell.KeyEnter, 0)
	count := len(sender.commands)
	a.typeText("new model")
	a.press(tcell.KeyEnter, 0)
	if len(sender.commands) != count || !strings.Contains(a.text(), "without spaces") {
		t.Fatal(sender.commands, a.text())
	}
	a.press(tcell.KeyEsc, 0)
	a.press(tcell.KeyEnter, 0)
	a.pasted("new-model")
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.AddModelCommand{Provider: "codex", Model: "new-model"}) {
		t.Fatal(sender.commands)
	}
}
