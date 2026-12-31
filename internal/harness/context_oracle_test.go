package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math/rand/v2"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func TestRegularCompactionMatchesRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	random := rand.New(rand.NewPCG(210, 1026))
	for index := 0; index < 160; index++ {
		request := models.Request{System: "host policy", MaxOutputTokens: 512, Tools: []models.ToolDefinition{}}
		for interaction := 0; interaction < random.IntN(7)+1; interaction++ {
			request.Messages = append(request.Messages, models.UserMessage(fmt.Sprintf("user %d instruction", interaction)))
			for turn := 0; turn < random.IntN(4)+1; turn++ {
				text := strings.Repeat([]string{"work ", "héllo🙂 ", "\n[recovery limitation]\n"}[random.IntN(3)], random.IntN(800)+1)
				if random.IntN(3) == 0 {
					id := fmt.Sprintf("c%d_%d", interaction, turn)
					request.Messages = append(request.Messages, models.Message{Role: "assistant", Text: "calling tool", ToolCalls: []models.ToolCall{{ID: id, Name: "read", Arguments: jsontext.Value(`{"path":"a.go"}`)}}}, models.ToolMessage(id, text, random.IntN(3) == 0))
				} else {
					request.Messages = append(request.Messages, models.AssistantText(text))
				}
			}
		}
		after := []int{0, 1, 500, 100000}[random.IntN(4)]
		keep := []int{1, 100, 1000, 20000}[random.IntN(4)]
		manual := index%4 == 0
		force := index%5 == 0
		full := index%13 == 0
		cancelled := index%19 == 0
		carried := ""
		if index%6 == 0 {
			carried = "prior summary"
		}
		steps := []models.Step{}
		for range 4 {
			steps = append(steps, models.Step{Reply: models.Reply{Text: "summary", Usage: models.Usage{InputTokens: 12, OutputTokens: 4}}})
		}
		if index%11 == 0 {
			failure := "offline"
			steps[0].Error = &failure
		}
		provider := models.NewScripted(steps)
		manager := NewContextManager(provider).WithCompactKeepRecentTokens(keep).WithCompactAfterTokens(after).WithCompactSummaryTokens(1000)
		if manual {
			manager.CompactNext()
		}
		if full {
			manager.UseFullContextOnce()
		}
		if carried != "" {
			manager.SetCarriedSummary(carried)
		}
		input := map[string]any{"op": "context", "request": request, "steps": steps, "keep": keep, "after": after, "summary_tokens": 1000, "manual": manual, "recover": force, "full": full, "cancelled": cancelled, "carried": nil}
		if carried != "" {
			input["carried"] = carried
		}
		expected := oracle.exchange(t, input)
		ctx, cancel := context.WithCancel(context.Background())
		if cancelled {
			cancel()
		}
		var result *models.Request
		var usage []models.Usage
		var err error
		if force {
			result, usage, err = manager.Recover(ctx, request, nil, nil)
		} else {
			var prepared models.Request
			prepared, usage, err = manager.Prepare(ctx, request, nil, nil)
			if err == nil {
				result = &prepared
			}
		}
		cancel()
		var failure any
		if err != nil {
			failure = err.Error()
		}
		got := mustJSON(map[string]any{"request": result, "error": failure, "usage": usage, "requests": provider.Requests(), "carried": manager.CarriedSummary()})
		if !jsonEqual(got, expected) {
			var want map[string]jsontext.Value
			if err := json.Unmarshal(expected, &want); err != nil {
				t.Fatal(err)
			}
			actual, _ := parseObject(got)
			for key, value := range actual {
				if !jsonEqual(value, want[key]) {
					t.Errorf("case %d field %s differs: Go %s Rust %s", index, key, value, want[key])
				}
			}
			t.Fatalf("case %d after=%d keep=%d manual=%v recover=%v", index, after, keep, manual, force)
		}
	}
}
