package harness

import (
	"context"
	"encoding/json/jsontext"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

func TestContextCheckpointSurvivesJournalReopenAndSecondCompaction(t *testing.T) {
	state := t.TempDir()
	session, path := newTestSession(t, state, "context-restore", filepath.Join(state, "workspace"))
	request := compactionFixture()
	for _, message := range request.Messages {
		if err := session.Append(mustJSON(map[string]any{"type": "message", "message": message})); err != nil {
			t.Fatal(err)
		}
	}
	originalRecords := append([]jsontext.Value(nil), session.Records()...)
	save := func(provider *models.Scripted) models.Request {
		t.Helper()
		history, err := session.History()
		if err != nil {
			t.Fatal(err)
		}
		request.Messages = history
		manager := NewContextManager(provider)
		manager.CompactNext()
		prepared, _, err := manager.Prepare(context.Background(), request, session.Records(), nil)
		if err != nil {
			t.Fatal(err)
		}
		transition, err := agent.CheckpointTransition(session.Records(), history, prepared.Messages)
		if err != nil || transition == nil {
			t.Fatal("no valid durable transition", err)
		}
		checkpoint := map[string]any{"type": "context_checkpoint", "through": transition.Through, "active_from": transition.ActiveFrom, "summary": transition.Summary, "preserved_users": transition.PreservedUsers, "context_tokens": prepared.EstimatedTokens()}
		if err := session.Append(mustJSON(checkpoint)); err != nil {
			t.Fatal(err)
		}
		if err := session.Close(); err != nil {
			t.Fatal(err)
		}
		session, err = OpenSessionComplete(path)
		if err != nil {
			t.Fatal(err)
		}
		restored, err := session.History()
		if err != nil {
			t.Fatal(err)
		}
		if !jsonEqual(mustJSON(restored), mustJSON(prepared.Messages)) {
			t.Fatalf("restored context differs: got %s want %s", mustJSON(restored), mustJSON(prepared.Messages))
		}
		return prepared
	}
	firstProvider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "first saved summary"}}})
	first := save(firstProvider)
	if !strings.Contains(first.Messages[0].Text, "first saved summary") {
		t.Fatal("first summary missing")
	}
	for _, message := range []models.Message{models.UserMessage("third task"), models.AssistantText("third task progress")} {
		if err := session.Append(mustJSON(map[string]any{"type": "message", "message": message})); err != nil {
			t.Fatal(err)
		}
	}
	secondProvider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "second saved summary"}}})
	second := save(secondProvider)
	if !strings.Contains(second.Messages[0].Text, "second saved summary") {
		t.Fatal("second summary missing")
	}
	if !agent.CompleteContextGroups(second.Messages) {
		t.Fatal("reopened checkpoint lost tool group integrity")
	}
	full, err := session.FullRecords()
	if err != nil {
		t.Fatal(err)
	}
	for i, record := range originalRecords {
		if !jsonEqual(record, full[i]) {
			t.Fatalf("archived journal entry %d changed", i)
		}
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestDamagedSummariesCannotReplaceContext(t *testing.T) {
	for name, reply := range map[string]models.Reply{
		"empty": {}, "whitespace": {Text: " \n\t"},
		"tools":     {Text: "not a summary", ToolCalls: []models.ToolCall{{ID: "c", Name: "read", Arguments: jsontext.Value(`{}`)}}},
		"truncated": {Text: "unfinished", Truncated: true},
	} {
		t.Run(name, func(t *testing.T) {
			steps := []models.Step{{Reply: reply}, {Reply: reply}, {Reply: reply}, {Reply: reply}}
			manager := NewContextManager(models.NewScripted(steps))
			manager.CompactNext()
			manager.SetCarriedSummary("previous summary")
			request := compactionFixture()
			before := string(mustJSON(request))
			_, _, err := manager.Prepare(context.Background(), request, nil, nil)
			if err == nil {
				t.Fatal("damaged summary accepted")
			}
			if got := manager.CarriedSummary(); got == nil || *got != "previous summary" {
				t.Fatal("damaged summary changed carried state")
			}
			if string(mustJSON(request)) != before {
				t.Fatal("damaged summary changed durable messages")
			}
		})
	}
}
