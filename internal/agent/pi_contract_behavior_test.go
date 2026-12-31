package agent

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
)

func TestPiImageEstimatesIgnoreEncodedBytes(t *testing.T) {
	image, err := models.NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
	if err != nil {
		t.Fatal(err)
	}
	message := models.UserMessage("look")
	message.Images = []models.ImagePart{image}
	if EstimateTokens(message) != 1201 {
		t.Error(EstimateTokens(message))
	}
	message.Images = append(message.Images, image)
	if EstimateTokens(message) != 2401 {
		t.Error(EstimateTokens(message))
	}
}

func TestPiTruncationPreservesCompleteLinesAndUnicode(t *testing.T) {
	if text, cut := PiTruncate("zero\nfalse\n", true); text != "zero\nfalse\n" || cut {
		t.Error(text, cut)
	}
	if text, cut := PiTruncate(strings.Repeat("x", PiMaxBytes+1), false); text != "" || !cut {
		t.Error("partial long line survived", len(text), cut)
	}
	if text, cut := PiTruncate(strings.Repeat("🦀", PiMaxBytes), true); len(text) != PiMaxBytes || !cut || !utf8.ValidString(text) {
		t.Error("Unicode tail differs", len(text), cut)
	}
	if text, cut := PiTruncate(strings.Repeat("a\n", 2001), false); !cut || len(strings.Split(text, "\n")) != 2000 {
		t.Error("head line boundary differs", len(text), cut)
	}
}

func splitCompactionMessages() []models.Message {
	assistant := models.AssistantText("working")
	assistant.ToolCalls = []models.ToolCall{{ID: "id", Name: "read", Arguments: jsontext.Value(`{"path":"a","zero":0,"flag":false}`)}}
	assistant.ProviderData = jsontext.Value(`{"spore_reasoning":"PRIVATE"}`)
	return []models.Message{
		models.UserMessage("old"), models.AssistantText("done"), models.UserMessage("new"), assistant,
		models.ToolMessage("id", strings.Repeat("x", 20000), false),
	}
}

func TestPiCompactionAvoidsToolResultCutAndPrivateReasoning(t *testing.T) {
	messages := splitCompactionMessages()
	plan := PrepareCompaction(messages, 100, 1024, 1024)
	if plan == nil || plan.Cut != 3 {
		t.Fatal("bad compaction cut", plan)
	}
	for _, request := range plan.Requests {
		if strings.Contains(request.Messages[0].Text, "PRIVATE") {
			t.Error("summary request includes private reasoning")
		}
	}
	view := plan.Finish(messages, []string{"history", "turn"})
	if len(view) != 3 || view[1].Role != "assistant" || view[2].ToolCallID == nil || *view[2].ToolCallID != "id" {
		t.Fatal("compaction lost tool pairing", view)
	}
	if !ShouldCompact(messages, 1000, 100) || ShouldCompact(nil, 1000, 100) {
		t.Error("compaction trigger differs")
	}
}

func TestPiManualCompactionKeepsLatestInteraction(t *testing.T) {
	summary := models.UserMessage("The conversation history before this point was compacted into the following summary:\n\n<summary>\nold summary\n</summary>")
	messages := []models.Message{summary, models.UserMessage("first question"), models.AssistantText("first answer"),
		models.UserMessage("second question"), models.AssistantText("second answer")}
	plan := PrepareManualCompaction(messages, 1024, 1024)
	if plan == nil || plan.Cut != 3 || len(plan.Requests) != 1 {
		t.Fatal("manual compaction cut differs", plan)
	}
	request := plan.Requests[0].Messages[0].Text
	if !strings.Contains(request, "first question") || !strings.Contains(request, "first answer") || strings.Contains(request, "second question") {
		t.Error("wrong summary span", request)
	}
	view := plan.Finish(messages, []string{"merged summary"})
	if len(view) != 3 || !strings.Contains(view[0].Text, "merged summary") || view[1].Text != "second question" || view[2].Text != "second answer" {
		t.Error("manual compaction lost recent messages", view)
	}
	if PrepareManualCompaction(messages[3:], 1024, 1024) != nil ||
		PrepareManualCompaction([]models.Message{summary, models.UserMessage("only question"), models.AssistantText("only answer")}, 1024, 1024) != nil {
		t.Error("compacted a view without a completed older interaction")
	}
}

func TestPiSummaryCapsFollowSplitAndModelLimits(t *testing.T) {
	plan := PrepareCompaction(splitCompactionMessages(), 100, 16384, 10000)
	if plan == nil || !plan.split || len(plan.Requests) != 2 {
		t.Fatal("split compaction missing", plan)
	}
	for _, request := range plan.Requests {
		if request.MaxOutputTokens != 8000 {
			t.Error(request.MaxOutputTokens)
		}
	}
	history := []models.Message{models.UserMessage("old question"), models.AssistantText("old answer"), models.UserMessage("current question")}
	for _, modelLimit := range []int{16384, 2048} {
		plan := PrepareManualCompaction(history, modelLimit, 4096)
		if plan == nil || plan.split || len(plan.Requests) != 1 || plan.Requests[0].MaxOutputTokens != uint(min(modelLimit, 4096)) {
			t.Error("manual summary limit differs", modelLimit, plan)
		}
	}
}

func TestPiFailedSummariesCannotReplaceContext(t *testing.T) {
	for _, reply := range []models.Reply{{}, {Text: "partial", Truncated: true}} {
		if ValidateSummary(reply) == nil {
			t.Error("invalid summary accepted", reply)
		}
	}
}
