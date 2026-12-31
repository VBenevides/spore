package harness

import (
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func TestLivePageCountsSideConversations(t *testing.T) {
	app := compactionApp(t, false, []string{summaryReply("done", "end_turn", false)},
		said("user", "first"), said("assistant", "answer"), `{"type":"btw_message","prompt":"side","reply":"one"}`)
	events := make(chan agent.Event, 256)
	if _, err := app.RunPrompt(t.Context(), "second", events); err != nil {
		t.Fatal(err)
	}
	close(events)
	for event := range events {
		if saved, ok := event.(agent.PromptSavedEvent); ok {
			if saved.Total != 3 {
				t.Fatal(saved.Total)
			}
			return
		}
	}
	t.Fatal("no prompt_saved event")
}
