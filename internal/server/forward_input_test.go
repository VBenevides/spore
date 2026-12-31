package server

import (
	"strings"
	"testing"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/protocol"
)

// The server forwards only some arguments, so the input line travels with them.
func TestForwardedToolStartKeepsTheInput(t *testing.T) {
	forwarded := forwardAgentEvent(protocol.ToolStartedEvent{ID: "c", Name: "browser_use",
		Arguments: jsontext.Value(`{"action":"run","command":{"command":"type","selector":"#p","text":"hunter2"}}`)})
	event := forwarded.(protocol.ToolStartedEvent)
	line := protocol.ShownInput(event.Name, event.Arguments)
	if !strings.Contains(line, `"selector":"#p"`) || strings.Contains(string(event.Arguments), "hunter2") {
		t.Fatal(line, string(event.Arguments))
	}
}
