package agent

import (
	"context"
	"encoding/json/jsontext"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

type screenFake struct{ shown bool }

func (s *screenFake) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "computer_use"}
}
func (*screenFake) ReadOnly() bool { return false }
func (*screenFake) Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error) {
	return "", nil
}
func (s *screenFake) Screen() (models.ImagePart, bool) {
	return models.ImagePart{MediaType: "image/png"}, s.shown
}

func TestRequestCarriesTheScreenOfTheCurrentPrompt(t *testing.T) {
	tool := &screenFake{shown: true}
	a, err := New(nil, []Tool{tool}, nil, policy.ToolPolicy{})
	if err != nil {
		t.Fatal(err)
	}
	user := models.Message{Role: "user", Text: "look"}
	call := models.Message{Role: "assistant", ToolCalls: []models.ToolCall{{ID: "c", Name: "computer_use"}}}
	tools := []models.ToolDefinition{tool.Definition()}
	added := func(tools []models.ToolDefinition, messages ...models.Message) bool {
		request := a.withScreen(models.Request{Tools: tools, Messages: messages})
		last := request.Messages[len(request.Messages)-1]
		return len(request.Messages) == len(messages)+1 && last.Text == models.ScreenNote && len(last.Images) == 1
	}
	done, failed := models.ToolMessage("c", "{}", false), models.ToolMessage("c", "denied", true)
	if !added(tools, user, call, done) {
		t.Fatal("no screen after a successful call")
	}
	// A later call of a tool without a screen keeps the picture.
	a.SetTool("other", &screenFake{})
	other := models.Message{Role: "assistant", ToolCalls: []models.ToolCall{{ID: "o", Name: "other"}}}
	if !added(tools, user, call, done, other, models.ToolMessage("o", "{}", false)) {
		t.Fatal("another tool removed the screen")
	}
	if added(tools, user, call, failed) || added(tools, user, call, done, user) || added(nil, user, call, done) || added(tools, user) {
		t.Fatal("a screen was added")
	}
	tool.shown = false
	if added(tools, user, call, done) {
		t.Fatal("a screen without a picture")
	}
}
