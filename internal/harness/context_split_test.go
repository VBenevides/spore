package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

type wideProvider struct{ *models.Scripted }

func (p wideProvider) Model() models.ModelInfo {
	model := models.ScriptedModel()
	model.ContextTokens = 500_000
	return model
}

// splitManager compacts at 400k tokens and keeps a 20k tail.
func splitManager(summaries ...string) (*ContextManager, *models.Scripted) {
	steps := []models.Step{}
	for _, summary := range summaries {
		steps = append(steps, models.Step{Reply: models.Reply{Text: summary}})
	}
	script := models.NewScripted(steps)
	manager := NewContextManager(wideProvider{script}).WithContextPrune(ContextPruneConfig{Enabled: false}).
		WithCompactThresholdPercent(80).WithCompactAfterTokens(512_000).WithCompactKeepRecentTokens(20_000)
	return manager, script
}

func toolGroups(groups, chars int) []models.Message {
	messages := []models.Message{models.UserMessage("Implement the task. Never delete user files. Preserve Unicode 界.")}
	for index := range groups {
		id := fmt.Sprintf("tool-%d", index)
		messages = append(messages,
			models.AssistantMessage(models.Reply{ToolCalls: []models.ToolCall{{ID: id, Name: "fixture",
				Arguments: jsontext.Value(fmt.Sprintf(`{"index":%d}`, index))}}}, false),
			models.ToolMessage(id, strings.Repeat("x", chars), false))
	}
	return messages
}

func splitRequest(messages []models.Message) models.Request {
	return models.Request{System: "Keep all host checks.", Messages: slices.Clone(messages), MaxOutputTokens: 1024}
}

// full prepares a request after the provider reports a full context.
func full(t *testing.T, manager *ContextManager, messages []models.Message) (models.Request, error) {
	t.Helper()
	manager.Observe(models.Usage{InputTokens: 410_000})
	next, err := manager.build(t.Context(), splitRequest(messages), &[]models.Usage{}, nil)
	return next, err
}

func mustFull(t *testing.T, manager *ContextManager, messages []models.Message) []models.Message {
	t.Helper()
	next, err := full(t, manager, messages)
	if err != nil {
		t.Fatal(err)
	}
	return next.Messages
}

func messageRecords(records []jsontext.Value, messages ...models.Message) []jsontext.Value {
	for _, message := range messages {
		data, err := json.Marshal(map[string]any{"type": "message", "message": message})
		if err != nil {
			panic(err)
		}
		records = append(records, data)
	}
	return records
}

func rawSession(messages ...models.Message) []jsontext.Value {
	return messageRecords([]jsontext.Value{jsontext.Value(`{"type":"session","page_context_version":1}`)}, messages...)
}

func splitCheckpoint(t *testing.T, records []jsontext.Value, history, next []models.Message) jsontext.Value {
	t.Helper()
	cut, err := agent.CheckpointTransition(records, history, next)
	if err != nil || cut == nil {
		t.Fatal("no checkpoint", err)
	}
	data, err := json.Marshal(map[string]any{"type": "context_checkpoint", "through": cut.Through,
		"active_from": cut.ActiveFrom, "summary": cut.Summary, "preserved_users": cut.PreservedUsers})
	if err != nil {
		t.Fatal(err)
	}
	return data
}

// sameText compares the parts that the model reads.
func sameText(a, b []models.Message) bool {
	return slices.EqualFunc(a, b, func(a, b models.Message) bool { return modelMessagesEqual(a, b) })
}

// commit adds the checkpoint and checks that a restore gives the new context.
func commit(t *testing.T, records []jsontext.Value, history, next []models.Message) []jsontext.Value {
	t.Helper()
	records = append(records, splitCheckpoint(t, records, history, next))
	restored, err := Restore(records)
	if err != nil || !sameText(restored, next) {
		t.Fatal("restore", len(restored), len(next), err)
	}
	return records
}

func hasText(messages []models.Message, text string) bool {
	return slices.ContainsFunc(messages, func(m models.Message) bool { return m.Text == text })
}

func exchange(user, answer string) []models.Message {
	return []models.Message{models.UserMessage(user), models.AssistantMessage(models.Reply{Text: answer}, false)}
}

func users(messages []models.Message) []string {
	texts := []string{}
	for _, message := range messages {
		if message.Role == "user" {
			texts = append(texts, message.Text)
		}
	}
	return texts
}

func TestRecordCutKeepsInstructionsAndReopensTwice(t *testing.T) {
	path := filepath.Join(t.TempDir(), "session.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	reopen := func() {
		t.Helper()
		testutil.Close(t, session)
		if session, err = OpenSession(path); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { testutil.Close(t, session) })
	}
	original := toolGroups(84, 10_000)
	for _, record := range rawSession(original...) {
		appendRecords(t, session, string(record))
	}
	appendRecords(t, session, `{"type":"steering","prompt_id":2,"id":"constraint","text":"Do not change dependencies."}`)
	original[0].Text += "\n\n[Additional input from the user during this interaction]\nDo not change dependencies."
	manager, script := splitManager("facts", "facts")
	if manager.CompactionLimit() != 400_000 {
		t.Fatal(manager.CompactionLimit())
	}
	next := mustFull(t, manager, original)
	tail := next[2:]
	tokens := splitRequest(tail).EstimatedTokens()
	if !sameText(next[1:2], original[:1]) || len(users(next)) != 1 || !agent.CompleteContextGroups(next) ||
		!strings.Contains(next[0].Text, "without restarting") || len(tail) == 0 ||
		!sameText(original[len(original)-len(tail):], tail) || tokens > 20_100 || tokens <= 15_000 {
		t.Fatal("cut", len(next), tokens)
	}
	appendRecords(t, session, string(splitCheckpoint(t, session.Records(), original, next)))
	pages := IndexPages(session.Records())
	if last := pages[len(pages)-1]; last.Archived == nil || *last.Archived {
		t.Fatal("page", last)
	}
	reopen()
	history, err := session.History()
	if err != nil || !sameText(history, next) {
		t.Fatal(err)
	}
	appendRecords(t, session, `{"type":"steering","prompt_id":2,"id":"later","text":"Also preserve permissions."}`)
	history[1].Text += "\n\n[Additional input from the user during this interaction]\nAlso preserve permissions."
	user := history[1].Text
	for _, message := range toolGroups(12, 10_000)[1:] {
		for i := range message.ToolCalls {
			message.ToolCalls[i].ID = "later-" + message.ToolCalls[i].ID
		}
		if message.ToolCallID != nil {
			id := "later-" + *message.ToolCallID
			message.ToolCallID = &id
		}
		appendRecords(t, session, string(messageRecords(nil, message)[0]))
		history = append(history, message)
	}
	if restored, err := session.History(); err != nil || !sameText(restored, history) {
		t.Fatal(err)
	}
	second := mustFull(t, manager, history)
	if !slices.Equal(users(second), []string{user}) || len(script.Requests()) != 2 {
		t.Fatal(users(second))
	}
	appendRecords(t, session, string(splitCheckpoint(t, session.Records(), history, second)))
	reopen()
	if history, err = session.History(); err != nil || !sameText(history, second) {
		t.Fatal(err)
	}
}

func TestRecordCutFollowsALegacyCheckpoint(t *testing.T) {
	records := messageRecords(nil, exchange("legacy prompt", "legacy answer")...)
	records = messageRecords(records, toolGroups(4, 40_000)...)
	records = append(records, jsontext.Value(`{"type":"context_checkpoint","through":1,"active_from":3,"summary":"legacy summary"}`))
	history, err := Restore(records)
	if err != nil {
		t.Fatal(err)
	}
	manager, _ := splitManager("facts")
	commit(t, records, history, mustFull(t, manager, history))
}

func TestMalformedCutsAreRejected(t *testing.T) {
	original := toolGroups(4, 40_000)
	records := messageRecords(nil, original...)
	manager, _ := splitManager("facts")
	next := mustFull(t, manager, original)
	checkpoint := splitCheckpoint(t, records, original, next)
	var cut map[string]any
	if err := json.Unmarshal(checkpoint, &cut); err != nil {
		t.Fatal(err)
	}
	active := int(cut["active_from"].(float64))
	for _, corruption := range []string{"tool_result", "user", "position", "through", "orphan", "pending"} {
		bad := map[string]any{}
		if err := json.Unmarshal(checkpoint, &bad); err != nil {
			t.Fatal(err)
		}
		damaged := slices.Clone(records)
		switch corruption {
		case "tool_result":
			bad["active_from"] = 3
		case "user":
			bad["preserved_users"].([]any)[0].(map[string]any)["text"] = "Changed instructions"
		case "position":
			bad["active_from"] = 9999
		case "through":
			bad["through"] = 2
		case "orphan":
			damaged[active] = jsontext.Value(strings.Replace(string(damaged[active]), `"tool_call_id":"`, `"tool_call_id":"missing-`, 1))
			damaged[active] = jsontext.Value(strings.Replace(string(damaged[active]), `"id":"`, `"id":"other-`, 1))
		case "pending":
			damaged = damaged[:len(damaged)-1]
		}
		data, err := json.Marshal(bad)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := Restore(append(damaged, data)); err == nil {
			t.Error("accepted", corruption)
		}
	}
	changed := slices.Clone(next)
	changed[1].Text = "Different user prompt"
	orphan := []models.Message{models.AssistantMessage(models.Reply{Text: "summary"}, false), original[0], original[len(original)-1]}
	for name, invalid := range map[string][]models.Message{"user": changed, "orphan": orphan} {
		if cut, err := agent.CheckpointTransition(records, original, invalid); err == nil {
			t.Error("accepted", name, cut)
		}
	}
	duplicate := slices.Clone(next)
	duplicate[0].Text = "A different summary without removing more history"
	if cut, err := agent.CheckpointTransition(append(records, checkpoint), next, duplicate); err == nil {
		t.Error("accepted a second cut at the same place", cut)
	}
}

func TestOversizedContextStops(t *testing.T) {
	overflow := func(err error) bool {
		return err != nil && strings.Contains(err.Error(), "compacted context and output reservation")
	}
	manager, script := splitManager("facts")
	original := toolGroups(3, 40_000)
	original[0] = models.UserMessage(strings.Repeat("u", 2_000_000))
	if _, err := full(t, manager, original); !overflow(err) || len(script.Requests()) != 1 {
		t.Fatal("instructions", err)
	}

	manager, script = splitManager("first", "second")
	history := append(exchange("old instruction", "old answer"), exchange("loaded question", "loaded answer")...)
	records := rawSession(history...)
	records = commit(t, records, history, mustFull(t, manager, history))
	loaded, err := Restore(records)
	if err != nil {
		t.Fatal(err)
	}
	loaded = append(loaded, models.UserMessage(strings.Repeat("u", 2_000_000)))
	if _, err := full(t, manager, loaded); !overflow(err) || len(script.Requests()) != 2 {
		t.Fatal("interaction", err)
	}

	// The newest group stays whole, and no summary repeats.
	manager, script = splitManager("facts")
	big := toolGroups(2, 100_000)
	next := mustFull(t, manager, big)
	if !sameText(next[2:], big[3:]) || !agent.CompleteContextGroups(next) {
		t.Fatal(len(next))
	}
	if again := mustFull(t, manager, next); !sameText(again, next) || len(script.Requests()) != 1 {
		t.Fatal("repeated summary")
	}
	// A pending group and a single group are never split.
	for _, messages := range [][]models.Message{big[:len(big)-1], toolGroups(1, 100_000)} {
		manager, script = splitManager()
		if next := mustFull(t, manager, messages); !sameText(next, messages) || len(script.Requests()) != 0 {
			t.Fatal("split", len(messages))
		}
	}
}

func TestFailedSummaryKeepsTheHistory(t *testing.T) {
	failure := "summary unavailable"
	script := models.NewScripted([]models.Step{{Error: &failure}})
	manager := NewContextManager(wideProvider{script}).WithCompactAfterTokens(512_000).WithCompactKeepRecentTokens(20_000)
	original := toolGroups(3, 40_000)
	if _, err := full(t, manager, original); err == nil || len(script.Requests()) != 1 {
		t.Fatal(err)
	}
	cancelled, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := manager.build(cancelled, splitRequest(original), &[]models.Usage{}, nil); !errors.Is(err, models.ErrCancelled) || len(script.Requests()) != 1 {
		t.Fatal(err)
	}
}

func TestRepeatedCompactionDropsArchivedUsers(t *testing.T) {
	manager, script := splitManager("first summary facts", "second summary facts")
	current := exchange("current loaded question", "current answer")
	history := append(exchange("old loaded instruction", "old answer"), current...)
	records := rawSession(history...)
	first := mustFull(t, manager, history)
	if !sameText(first[1:2], history[:1]) || !sameText(first[2:], current) || !hasText(script.Requests()[0].Messages, "old answer") {
		t.Fatal("first", users(first))
	}
	records = commit(t, records, history, first)
	added := exchange("new current question", "new answer")
	records = messageRecords(records, added...)
	loaded, err := Restore(records)
	if err != nil || !sameText(loaded, append(slices.Clone(first), added...)) {
		t.Fatal(err)
	}
	second := mustFull(t, manager, loaded)
	input, err := json.Marshal(script.Requests()[1])
	if err != nil {
		t.Fatal(err)
	}
	if hasText(second, "old loaded instruction") || !strings.Contains(second[0].Text, "second summary facts") ||
		!hasText(second, "current loaded question") || !sameText(second[len(second)-2:], added) ||
		!strings.Contains(string(input), "first summary facts") || !strings.Contains(string(input), "new current question") ||
		strings.Contains(string(input), "old loaded instruction") {
		t.Fatal("second", users(second), string(input))
	}
	commit(t, records, loaded, second)
}

func TestRepeatedCompactionKeepsAContinuation(t *testing.T) {
	manager, _ := splitManager("first summary", "second summary")
	original := append(exchange("first task", "first answer"), exchange("Continue the interrupted work", "continued answer")...)
	records := rawSession(original[:2]...)
	records = append(records, agent.ContinuationRecord("Continue the interrupted work"))
	records = messageRecords(records, original[3])
	first := mustFull(t, manager, original)
	records = commit(t, records, original, first)
	added := exchange("next question", "next answer")
	records = messageRecords(records, added...)
	loaded, err := Restore(records)
	if err != nil {
		t.Fatal(err)
	}
	second := mustFull(t, manager, loaded)
	if !hasText(second, "Continue the interrupted work") || !sameText(second[len(second)-2:], added) {
		t.Fatal(users(second))
	}
	commit(t, records, loaded, second)
}

func TestLargeArchivedUserLeavesTheNextCheckpoint(t *testing.T) {
	huge := strings.Repeat("u", 1_600_000)
	history := append(exchange(huge, "old answer"), exchange("current question", "current answer")...)
	records := rawSession(history...)
	manager, _ := splitManager("first summary", "second summary")
	first := mustFull(t, manager, history)
	records = commit(t, records, history, first)
	if len(records[len(records)-1]) >= 2*1024*1024 {
		t.Fatal("record size", len(records[len(records)-1]))
	}
	records = messageRecords(records, exchange("new question", "new answer")...)
	loaded, err := Restore(records)
	if err != nil || !hasText(loaded, huge) {
		t.Fatal(err)
	}
	second := mustFull(t, manager, loaded)
	records = commit(t, records, loaded, second)
	if hasText(second, huge) || len(records[len(records)-1]) >= 64*1024 {
		t.Fatal("kept the huge message", len(records[len(records)-1]))
	}
}
