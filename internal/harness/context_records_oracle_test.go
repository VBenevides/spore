package harness

import (
	"context"
	"encoding/json/jsontext"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

func TestRecordAwareCompactionMatchesRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	for index := 0; index < 12; index++ {
		request := compactionFixture()
		records := []jsontext.Value{mustJSON(map[string]any{"type": "session"})}
		for _, message := range request.Messages {
			records = append(records, mustJSON(map[string]any{"type": "message", "message": message}))
		}
		initial := NewContextManager(models.NewScripted([]models.Step{{Reply: models.Reply{Text: "first summary"}}}))
		initial.CompactNext()
		first, _, err := initial.Prepare(context.Background(), request, records, nil)
		if err != nil {
			t.Fatal(err)
		}
		transition, err := agent.CheckpointTransition(records, request.Messages, first.Messages)
		if err != nil || transition == nil {
			t.Fatal(err)
		}
		records = append(records, mustJSON(map[string]any{"type": "context_checkpoint", "through": transition.Through, "active_from": transition.ActiveFrom, "summary": transition.Summary, "preserved_users": transition.PreservedUsers}))
		request.Messages = first.Messages
		if index%3 == 0 {
			records = append(records, mustJSON(map[string]any{"type": "context_checkpoint_reset"}))
		}
		for _, message := range []models.Message{models.UserMessage("new instruction"), models.AssistantText("new work")} {
			request.Messages = append(request.Messages, message)
			records = append(records, mustJSON(map[string]any{"type": "message", "message": message}))
		}
		reply := models.Reply{Text: "second summary", Usage: models.Usage{InputTokens: 12, OutputTokens: 4}}
		if index%4 == 0 {
			reply.Text = " "
		}
		steps := []models.Step{{Reply: reply}}
		keep := 1
		if index%2 == 0 {
			keep = 1000
		}
		recover := index >= 6
		expected := oracle.exchange(t, map[string]any{"op": "context", "request": request, "records": records, "steps": steps, "keep": keep, "after": 1, "summary_tokens": 1000, "manual": true, "recover": recover})
		provider := models.NewScripted(steps)
		manager := NewContextManager(provider).WithCompactKeepRecentTokens(keep).WithCompactAfterTokens(1).WithCompactSummaryTokens(1000)
		manager.CompactNext()
		var result *models.Request
		var usage []models.Usage
		if recover {
			result, usage, err = manager.Recover(context.Background(), request, records, nil)
		} else {
			var prepared models.Request
			prepared, usage, err = manager.Prepare(context.Background(), request, records, nil)
			if err == nil {
				result = &prepared
			}
		}
		var failure any
		if err != nil {
			failure = err.Error()
		}
		got := mustJSON(map[string]any{"request": result, "error": failure, "usage": usage, "requests": provider.Requests(), "carried": manager.CarriedSummary()})
		if !jsonEqual(got, expected) {
			t.Fatalf("record-aware case %d: Go %s Rust %s", index, got, expected)
		}
	}
}
