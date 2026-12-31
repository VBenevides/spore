package harness

import (
	"encoding/json/jsontext"
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
)

func pruneExchange(id, name, arguments, body string, failed bool) []models.Message {
	return []models.Message{
		{Role: "assistant", ToolCalls: []models.ToolCall{{ID: id, Name: name, Arguments: jsontext.Value(arguments)}}},
		models.ToolMessage(id, body, failed),
	}
}

// eagerPrune removes every protection.
func eagerPrune() PrunePolicy {
	policy := DefaultPrunePolicy()
	policy.KeepRecent, policy.KeepRecentGroups, policy.MinSavingChars = 0, 0, 0
	return policy
}

func pruned(policy PrunePolicy, exchanges ...[]models.Message) []string {
	messages := slices.Concat(exchanges...)
	PruneShared(messages, policy)
	texts := []string{}
	for index := 1; index < len(messages); index += 2 {
		texts = append(texts, messages[index].Text)
	}
	return texts
}

func TestPruneShapes(t *testing.T) {
	body := strings.Repeat("h", 8192) + "tailmarker"
	bash := func(id, body string, failed bool) []models.Message {
		return pruneExchange(id, "bash", `{"command":"ls"}`, body, failed)
	}
	text := pruned(eagerPrune(), bash("call-1", body, false))[0]
	if !strings.HasPrefix(text, strings.Repeat("h", DefaultBashHeadChars)) || !strings.HasSuffix(text, "tailmarker") ||
		!strings.Contains(text, "[... tool result middle pruned ...]") || len(text) >= len(body) {
		t.Fatal(text)
	}
	gated := eagerPrune()
	gated.MinSavingChars = DefaultMinSavingChars
	for name, got := range map[string]string{
		"saving gate": pruned(gated, bash("call-1", body, false))[0],
		"recent work": pruned(DefaultPrunePolicy(), bash("call-1", body, false))[0],
	} {
		if got != body {
			t.Error(name, len(got))
		}
	}
	failure := strings.Repeat("f", 20_000)
	texts := pruned(eagerPrune(), bash("call-1", failure, true), bash("call-2", failure, true), bash("call-3", "not found", true))
	for _, text := range texts[:2] {
		if !strings.HasPrefix(text, `[historical "bash" failure`) || !strings.Contains(text, "[... old failure body omitted ...]") ||
			!strings.HasSuffix(text, "[recovery: the session journal keeps the full failure]") || len(text) >= len(failure) {
			t.Fatal(text)
		}
	}
	if texts[2] != "not found" {
		t.Fatal(texts[2])
	}
	result := strings.Repeat("r", 40_000)
	custom := func(id, body string) []models.Message { return pruneExchange(id, "custom", `{}`, body, false) }
	texts = pruned(eagerPrune(), custom("call-1", result+"1"), custom("call-2", result))
	if texts[1] != result || !strings.HasPrefix(texts[0], `[pruned: old "custom" result`) || !strings.Contains(texts[0], "40001 bytes; status unchanged") {
		t.Fatal(texts[0][:80], len(texts[1]))
	}
	noticed := "[pruned: old \"custom\" result, 40000 bytes]\n" + result
	if got := pruned(eagerPrune(), custom("call-1", noticed))[0]; got != noticed {
		t.Fatal("a noticed body changed")
	}
}

func TestPruneSupersededResults(t *testing.T) {
	use := func(id, name, path, body string) []models.Message {
		return pruneExchange(id, name, `{"path":"`+path+`"}`, body, false)
	}
	for _, test := range []struct {
		exchanges [][]models.Message
		want      []string
	}{
		{[][]models.Message{use("1", "read", "src/lib.rs", "old body"), use("2", "read", "./src/lib.rs", "new body")},
			[]string{"[pruned: this read of src/lib.rs is out of date; the file was read again later]", "new body"}},
		{[][]models.Message{use("1", "read", "src/lib.rs", "body")}, []string{"body"}},
		{[][]models.Message{use("1", "edit", "src/lib.rs", "applied"), use("2", "read", "src/lib.rs", "fresh")},
			[]string{"[pruned: this edit result for src/lib.rs is out of date; the file was read again later]", "fresh"}},
		{[][]models.Message{use("1", "todo", "", "2 items"), use("2", "todo", "", "3 items")},
			[]string{"[pruned: a later todo result replaces this one]", "3 items"}},
	} {
		if got := pruned(eagerPrune(), test.exchanges...); !slices.Equal(got, test.want) {
			t.Error(got, test.want)
		}
	}
}

func TestPruneDuplicateCallKeepsTheLastOne(t *testing.T) {
	messages := []models.Message{}
	messages = append(messages, pruneExchange("duplicate", "read", `{"path":"old"}`, "", false)[0],
		pruneExchange("", "read", `{"path":"ignored"}`, "", false)[0],
		pruneExchange("duplicate", "edit", `{"path":"current","old_text":"`+strings.Repeat("x", 32768)+`","new_text":"replacement"}`, "", false)[0],
		models.ToolMessage("duplicate", "applied", false))
	messages = append(messages, pruneExchange("later", "read", `{"path":"current"}`, "fresh", false)...)
	messages = append(messages, models.ToolMessage("missing", "orphan", false))
	before := string(mustJSON(slices.Delete(slices.Clone(messages), 3, 4)))
	PruneShared(messages, eagerPrune())
	if messages[3].Text != "[pruned: this edit result for current is out of date; the file was read again later]" ||
		string(mustJSON(slices.Delete(slices.Clone(messages), 3, 4))) != before {
		t.Fatal(messages[3].Text)
	}
}

func longHistory(results int, body func(int) string) []models.Message {
	messages := []models.Message{}
	for index := range results {
		messages = append(messages, pruneExchange(fmt.Sprintf("call-%d", index), "custom", `{}`, body(index), false)...)
	}
	return messages
}

func TestPruneReliefTargetsAndEscalation(t *testing.T) {
	for results, want := range map[int]int{4: 0, 8: 4, 9: 4, 10: 4, 11: 4, 12: 8} {
		if got := reliefTargets(longHistory(results, func(int) string { return "x" }), 4, 4); len(got) != want {
			t.Error(results, got)
		}
	}
	messages := longHistory(8, func(index int) string { return fmt.Sprint(index) + strings.Repeat("r", 3999) })
	targets := reliefTargets(messages, 4, 4)
	if !shrinkResults(messages, targets, 1000, false) {
		t.Fatal("no change")
	}
	first := string(mustJSON(messages))
	if shrinkResults(messages, targets, 200, false) || string(mustJSON(messages)) != first {
		t.Fatal("sent bytes changed without force")
	}
	if !shrinkResults(messages, targets, 200, true) || string(mustJSON(messages)) == first {
		t.Fatal("force did not shorten")
	}
	if !strings.HasPrefix(messages[len(messages)-1].Text, "7rrrr") {
		t.Fatal("newest result changed")
	}
}

func TestPruneRepeatedResultsShareOneReference(t *testing.T) {
	body := strings.Repeat("r", 4000)
	messages := longHistory(8, func(int) string { return body })
	if !shrinkResults(messages, reliefTargets(messages, 4, 4), 1000, false) {
		t.Fatal("no change")
	}
	for _, index := range []int{1, 3, 5, 7} {
		text := messages[index].Text
		if !strings.HasPrefix(text, `[pruned: old "custom" result`) || !strings.Contains(text, evidenceReference(body)) ||
			!strings.Contains(text, "repeated unchanged evidence") || !strings.Contains(text, PruneMarker) ||
			strings.Contains(text, strings.Repeat("r", 16)) {
			t.Fatal(index, text)
		}
	}
	if messages[len(messages)-1].Text != body {
		t.Fatal("newest result changed")
	}
}

func TestPruneScalesNearLinearly(t *testing.T) {
	median := func(calls int) time.Duration {
		samples := []time.Duration{}
		for range 7 {
			proposal := models.Message{Role: "assistant"}
			results := []models.Message{}
			for index := range calls {
				id := fmt.Sprintf("call-%d", index)
				proposal.ToolCalls = append(proposal.ToolCalls, models.ToolCall{ID: id, Name: "read", Arguments: jsontext.Value(`{}`)})
				results = append(results, models.ToolMessage(id, strings.Repeat("x", 2000), false))
			}
			messages := append([]models.Message{models.UserMessage("task"), proposal}, results...)
			targets := reliefTargets(messages, 0, 1)
			start := time.Now()
			changed := shrinkResults(messages, targets, 100, false)
			samples = append(samples, time.Since(start))
			for _, message := range messages[2:] {
				if !changed || !strings.Contains(message.Text, PruneMarker) {
					t.Fatal("result not reduced")
				}
			}
		}
		slices.Sort(samples)
		return samples[len(samples)/2]
	}
	small, large := median(50), median(500)
	if large >= small*30+5*time.Millisecond {
		t.Fatal(small, large)
	}
}
