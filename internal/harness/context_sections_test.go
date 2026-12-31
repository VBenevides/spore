package harness

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// limitedProvider rejects a request with more message bytes than its limit.
type limitedProvider struct {
	*models.Scripted
	limit    int
	reply    func(text string) string
	requests []models.Request
	window   uint
}

func (p *limitedProvider) Model() models.ModelInfo {
	model := p.Scripted.Model()
	if p.window != 0 {
		model.ContextTokens, model.OutputTokens = p.window, 128_000
	}
	return model
}

func newLimitedProvider(limit int) *limitedProvider {
	return &limitedProvider{Scripted: models.NewScripted(nil), limit: limit, reply: func(string) string { return "rolling summary" }}
}

func (p *limitedProvider) Stream(_ context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	request = cloneRequestMessages(request)
	p.requests = append(p.requests, request)
	size := 0
	for _, message := range request.Messages {
		size += len(message.Text)
	}
	if size > p.limit {
		return models.Reply{}, models.ErrContextLimit
	}
	return models.Reply{Text: p.reply(request.Messages[0].Text), Usage: models.Usage{InputTokens: 100, OutputTokens: 10}}, nil
}

func sectionFixture(old string) models.Request {
	return models.Request{System: "host policy", MaxOutputTokens: 100, Tools: []models.ToolDefinition{}, Messages: []models.Message{
		models.UserMessage("preserve me"), models.AssistantText(old), models.UserMessage("current task"),
	}}
}

const sectionPrefix = "Previous section summary"

func TestContextSectionsKeepEverySourceByte(t *testing.T) {
	provider := newLimitedProvider(8_000)
	old := strings.Repeat("ação🦀", 5_000)
	events := make(chan agent.Event, 1024)
	result, usage, err := NewContextManager(provider).RecoverWithEvents(context.Background(), sectionFixture(old), events)
	if err != nil || len(usage) == 0 {
		t.Fatal(err, usage)
	}
	if !slices.ContainsFunc(result.Messages, func(m models.Message) bool { return m.Text == "preserve me" }) {
		t.Fatal("lost a user message")
	}
	source, standalone := "", ""
	sections := 0
	for _, request := range provider.requests {
		text := request.Messages[0].Text
		if len(request.Messages) != 1 {
			continue
		}
		if !strings.HasPrefix(text, sectionPrefix) {
			standalone = text
			continue
		}
		if len(text) > 8_000 {
			continue
		}
		if len(request.Tools) != 0 || sections > 0 && !strings.Contains(text, "rolling summary") {
			t.Fatal("bad section request")
		}
		sections++
		_, part, _ := strings.Cut(text, "serialized message):\n")
		source += part[:strings.LastIndex(part, "\n\nProduce one updated summary")]
	}
	if sections < 2 || source != standalone || !strings.Contains(source, old) {
		t.Fatal("source changed", sections, len(source), len(standalone))
	}
	stages := []protocol.ContextCompactionEvent{}
	for len(events) > 0 {
		if stage, ok := (<-events).(protocol.ContextCompactionEvent); ok {
			stages = append(stages, stage)
		}
	}
	all := ""
	inactive := 0
	for _, stage := range stages {
		if !stage.Active {
			inactive++
		}
		if stage.Stage != nil {
			all += *stage.Stage + "\n"
		}
	}
	if inactive != 1 || stages[len(stages)-1].Active || !strings.Contains(all, "summarizing section 2") || !strings.Contains(all, "100% complete") {
		t.Fatal(inactive, all)
	}
}

func TestContextSectionFailuresCommitNothing(t *testing.T) {
	// An empty section summary stops the recovery.
	provider := newLimitedProvider(8_000)
	provider.reply = func(string) string { return "" }
	manager := NewContextManager(provider)
	_, _, err := manager.RecoverRequest(context.Background(), sectionFixture(strings.Repeat("large transcript ", 3_000)))
	if err == nil || manager.CarriedSummary() != nil {
		t.Fatal(err, manager.CarriedSummary())
	}
	// The section requests have a fixed limit: one prefix, one standalone and
	// 64 sections.
	provider = newLimitedProvider(8_000)
	_, usage, err := NewContextManager(provider).RecoverRequest(context.Background(), sectionFixture(strings.Repeat("large transcript ", 70_000)))
	if !errors.Is(err, models.ErrContextLimit) || len(usage) == 0 || len(provider.requests) != 66 {
		t.Fatal(err, len(usage), len(provider.requests))
	}
}

func TestContextSectionSizeFollowsTokens(t *testing.T) {
	provider := newLimitedProvider(100_000)
	_, usage, err := NewContextManager(provider).RecoverRequest(context.Background(), sectionFixture(strings.Repeat("history ", 24_000)))
	if err != nil || len(usage) > 3 {
		t.Fatal(err, len(usage))
	}
	index := slices.IndexFunc(provider.requests, func(r models.Request) bool { return strings.HasPrefix(r.Messages[0].Text, sectionPrefix) })
	if index < 0 || len(provider.requests[index].Messages[0].Text) <= 32_000 {
		t.Fatal("the section limit counted bytes, not tokens", index)
	}
}

func TestContextSingleOversizedMessageFails(t *testing.T) {
	provider := newLimitedProvider(0)
	request := models.Request{MaxOutputTokens: 100, Tools: []models.ToolDefinition{}, Messages: []models.Message{
		models.UserMessage("indivisible constraints"), models.UserMessage("current"),
	}}
	_, usage, err := NewContextManager(provider).RecoverRequest(context.Background(), request)
	if !errors.Is(err, models.ErrContextLimit) || len(usage) != 0 || len(provider.requests) != 2 {
		t.Fatal(err, usage, len(provider.requests))
	}
	if !strings.Contains(provider.requests[1].Messages[0].Text, "indivisible constraints") {
		t.Fatal("the source was cut")
	}
}

func TestContextCompactionNeedsMeasuredPressure(t *testing.T) {
	// Opaque replay data and a measurement below the trigger start nothing.
	for _, measured := range []uint64{0, 133_700} {
		provider := newLimitedProvider(0)
		provider.window = 500_000
		manager := NewContextManager(provider).WithCompactAfterTokens(200_000)
		if measured != 0 {
			manager.Observe(models.Usage{InputTokens: measured, OutputTokens: 300})
		}
		old := models.AssistantText("Small visible answer.")
		old.ProviderData = []byte(`{"encrypted_content":"` + strings.Repeat("opaque", 200_000) + `"}`)
		request := models.Request{MaxOutputTokens: 100, Tools: []models.ToolDefinition{}, Messages: []models.Message{
			models.UserMessage("Earlier task"), old, models.UserMessage("Current task"),
		}}
		events := make(chan agent.Event, 8)
		result, usage, err := manager.Prepare(context.Background(), request, nil, events)
		if err != nil || len(usage) != 0 || len(provider.requests) != 0 || len(events) != 0 {
			t.Fatal(measured, err, usage, len(provider.requests), len(events))
		}
		if string(mustJSON(result)) != string(mustJSON(request)) {
			t.Fatal("request changed")
		}
	}
}
