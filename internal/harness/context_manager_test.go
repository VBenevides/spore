package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func compactionFixture() models.Request {
	return models.Request{System: "host policy", MaxOutputTokens: 512, Tools: []models.ToolDefinition{}, Messages: []models.Message{
		models.UserMessage("keep this instruction"), models.AssistantText(strings.Repeat("old work ", 100)),
		models.UserMessage("current task"), models.AssistantText("current progress"),
	}}
}

func TestContextManagerThresholds(t *testing.T) {
	for _, test := range []struct{ window, reserve, percent, absolute, want int }{
		{0, 16384, 80, 0, 0}, {0, 0, 80, 500, 500}, {100, 1000, 80, 0, 1},
		{100, 10, 80, 0, 80}, {100, 10, 100, 40, 40}, {100, 0, 0, 0, 100},
	} {
		if got := compactionLimit(test.window, test.reserve, test.percent, test.absolute); got != test.want {
			t.Errorf("%+v: %d", test, got)
		}
	}
	manager := NewContextManager(models.NewScripted(nil))
	manager.UpdateCompaction(12, 0, 2_000_000, 0)
	a, b, c, d := manager.CompactionSettings()
	if a != 12 || b != 1 || c != MaxCompactAfterTokens || d != 1 {
		t.Fatalf("settings %d %d %d %d", a, b, c, d)
	}
	manager.UpdateSummaryTokens(2_000_000)
	if manager.SummaryTokens() != MaxSummaryTokens {
		t.Fatal("summary ceiling")
	}
	manager.Observe(models.Usage{InputTokens: 10, CacheReadTokens: 20, OutputTokens: 5})
	policy, _ := manager.CompactionPolicy()
	if policy.MeasuredContextTokens == nil || *policy.MeasuredContextTokens != 35 {
		t.Fatal("measurement")
	}
	manager.ResetCompactionMeasurement()
	policy, _ = manager.CompactionPolicy()
	if policy.MeasuredContextTokens != nil {
		t.Fatal("stale measurement")
	}
}

func TestContextManagerCheckpointPreservesSource(t *testing.T) {
	provider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "saved progress", Usage: models.Usage{InputTokens: 12, OutputTokens: 4}}}})
	manager := NewContextManager(provider)
	request := compactionFixture()
	before := string(mustJSON(request))
	manager.CompactNext()
	result, usage, err := manager.Prepare(context.Background(), request, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if string(mustJSON(request)) != before {
		t.Fatal("source request changed")
	}
	if len(result.Messages) != 4 || !strings.Contains(result.Messages[0].Text, "saved progress") || result.Messages[1].Text != "keep this instruction" || result.Messages[2].Text != "current task" {
		t.Fatalf("messages %#v", result.Messages)
	}
	if len(usage) != 1 || usage[0].InputTokens != 12 {
		t.Fatalf("usage %#v", usage)
	}
	requests := provider.Requests()
	if len(requests) != 1 || requests[0].System != request.System || len(requests[0].Messages) != 3 {
		t.Fatalf("summary requests %#v", requests)
	}
	if !strings.Contains(requests[0].Messages[2].Text, "<kept>\ncurrent task\n</kept>") {
		t.Fatal("retained boundary missing")
	}
	if err := provider.AssertFinished(); err != nil {
		t.Fatal(err)
	}
}

func TestContextManagerFailureAndCancellationPreserveSource(t *testing.T) {
	for _, cancelled := range []bool{false, true} {
		t.Run(map[bool]string{false: "provider failure", true: "cancelled"}[cancelled], func(t *testing.T) {
			failure := "offline"
			provider := models.NewScripted([]models.Step{{Error: &failure}})
			manager := NewContextManager(provider)
			manager.SetCarriedSummary("previous")
			manager.CompactNext()
			request := compactionFixture()
			before := string(mustJSON(request))
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			if cancelled {
				cancel()
			}
			_, _, err := manager.Prepare(ctx, request, nil, nil)
			if err == nil {
				t.Fatal("expected failure")
			}
			if cancelled && !errors.Is(err, models.ErrCancelled) {
				t.Fatal(err)
			}
			if string(mustJSON(request)) != before {
				t.Fatal("source changed on failure")
			}
			if value := manager.CarriedSummary(); value == nil || *value != "previous" {
				t.Fatal("carried summary changed on failure")
			}
		})
	}
}

func TestContextManagerPruningKeepsJournalAndCachedPrefix(t *testing.T) {
	manager := NewContextManager(models.NewScripted(nil)).WithCompactAfterTokens(1)
	request := models.Request{System: "host", MaxOutputTokens: 512}
	request.Messages = append(request.Messages, models.UserMessage("work"))
	for i := 0; i < 16; i++ {
		id := itoaInt(i)
		request.Messages = append(request.Messages, models.Message{Role: "assistant", ToolCalls: []models.ToolCall{{ID: id, Name: "bash", Arguments: jsontext.Value(`{"command":"true"}`)}}}, models.ToolMessage(id, strings.Repeat("result "+id+" ", 2000), false))
	}
	source := string(mustJSON(request))
	first, err := manager.ModelView(request)
	if err != nil {
		t.Fatal(err)
	}
	if reflect.DeepEqual(first.Messages, request.Messages) {
		t.Fatal("nothing pruned under pressure")
	}
	if string(mustJSON(request)) != source {
		t.Fatal("journal messages mutated")
	}
	manager.WithCompactAfterTokens(1_000_000)
	second, err := manager.ModelView(request)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(first.Messages, second.Messages) {
		t.Fatal("sent prefix changed below pressure threshold")
	}
}

func TestAutomaticCompactionRetainsTheCurrentInteraction(t *testing.T) {
	provider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "required constraints carried separately"}}})
	manager := NewContextManager(provider)
	current := models.AssistantText("current response")
	current.ToolCalls = []models.ToolCall{{ID: "current-call", Name: "read", Arguments: jsontext.Value(`{}`)}}
	retained := []models.Message{models.UserMessage("current"), current, models.ToolMessage("current-call", "current result", false)}
	old := models.UserMessage(strings.Repeat("x", 70_000))
	request := models.Request{System: "protected system constraints", MaxOutputTokens: 100,
		Tools: []models.ToolDefinition{}, Messages: append([]models.Message{old}, retained...)}
	result, _, err := manager.Prepare(context.Background(), request, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(result.Messages) != len(retained)+2 || !reflect.DeepEqual(result.Messages[2:], retained) ||
		!reflect.DeepEqual(result.Messages[1], old) {
		t.Fatalf("messages %d %#v", len(result.Messages), result.Messages)
	}
	if len(provider.Requests()) != 1 || result.System != request.System {
		t.Fatal(len(provider.Requests()), result.System)
	}
}
