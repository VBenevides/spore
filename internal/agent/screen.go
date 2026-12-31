package agent

import (
	"slices"

	"github.com/VBenevides/spore/internal/models"
)

// ScreenTool is a tool whose result is a picture of a screen. A tool result
// cannot carry an image, so a request carries the latest picture at its end.
// The history does not keep it.
type ScreenTool interface {
	Screen() (models.ImagePart, bool)
}

// withScreen adds the screen when a screen tool succeeded since the last user
// message. A request without tools, such as a summary, gets none.
func (a *Agent) withScreen(request models.Request) models.Request {
	if len(request.Tools) == 0 {
		return request
	}
	tools := a.tools()
	calls := map[string]ScreenTool{}
	var shown ScreenTool
	for _, message := range request.Messages {
		if message.Role == "user" {
			clear(calls)
			shown = nil
		}
		for _, call := range message.ToolCalls {
			if tool, ok := tools[call.Name].(ScreenTool); ok {
				// A deferred tool is a ScreenTool also without a screen.
				if _, ok := tool.Screen(); ok {
					calls[call.ID] = tool
				}
			}
		}
		if message.ToolCallID != nil && !message.IsError && calls[*message.ToolCallID] != nil {
			shown = calls[*message.ToolCallID]
		}
	}
	if shown == nil {
		return request
	}
	if part, ok := shown.Screen(); ok {
		request.Messages = append(slices.Clip(request.Messages),
			models.Message{Role: "user", Text: models.ScreenNote, Images: []models.ImagePart{part}})
	}
	return request
}
