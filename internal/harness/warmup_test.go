package harness

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// warmHistory holds turns with long tool results, the first two equal.
func warmHistory(turns int) []models.Message {
	history := []models.Message{}
	for i := range turns {
		id := fmt.Sprint("call-", i)
		body := strings.Repeat(fmt.Sprintf("line %d of \"output\"\n", max(i, 1)), 400)
		history = append(history, models.UserMessage(fmt.Sprint("turn ", i)),
			models.Message{Role: "assistant", ToolCalls: []models.ToolCall{{ID: id, Name: "bash",
				Arguments: jsontext.Value(fmt.Sprintf(`{"command":"cat %d"}`, i))}}},
			models.Message{Role: "tool", ToolCallID: &id, Text: body})
	}
	return history
}

func forgetDigests() {
	digests.Lock()
	defer digests.Unlock()
	clear(digests.values)
	digests.bytes = 0
}

func viewOf(t *testing.T, history []models.Message, after int) string {
	t.Helper()
	manager := NewContextManager(models.NewScripted(nil)).WithCompactAfterTokens(after)
	view, err := manager.ModelView(models.Request{System: "s", Messages: history, MaxOutputTokens: 100})
	if err != nil {
		t.Fatal(err)
	}
	return fmt.Sprintf("%#v %d", view.Messages, view.EstimatedTokens())
}

// The pass keeps the digests that the first request needs, and the view that
// the model gets stays the same. E1: near the limit, pruning is done when the
// view is returned.
func TestWarmupKeepsTheRequest(t *testing.T) {
	history := warmHistory(40)
	forgetDigests()
	cold := viewOf(t, history, 1000)
	if !strings.Contains(cold, "[pruned:") && !strings.Contains(cold, "Stale tool output") &&
		!strings.Contains(cold, "[historical ") {
		t.Fatal("nothing was pruned")
	}
	forgetDigests()
	w := startWarmup(history)
	<-w.done
	for _, message := range history {
		if _, ok := digests.values[message.Text]; ok != (message.Role == "tool") {
			t.Fatal("digest of", message.Role, ok)
		}
	}
	if warm := viewOf(t, history, 1000); warm != cold {
		t.Fatal("the view changed")
	}
}

// E2: a request does not wait for the pass. E6: it compacts and prunes while
// the pass runs. Run with -race.
func TestWarmupRunsBesideARequest(t *testing.T) {
	history := warmHistory(120)
	forgetDigests()
	want := viewOf(t, history, 1000)
	forgetDigests()
	w := startWarmup(history)
	var work sync.WaitGroup
	for range 3 {
		work.Go(func() {
			if viewOf(t, history, 1000) != want {
				t.Error("the view changed")
			}
		})
	}
	work.Wait()
	w.stop()
}

// E3: a close stops the pass, and no goroutine stays.
func TestCloseStopsTheWarmup(t *testing.T) {
	app := liveApp(t, func(*Config) {})
	app.warm = startWarmup(warmHistory(2000))
	done := app.warm.done
	if err := app.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-done:
	default:
		t.Fatal("the pass runs after the close")
	}
}

// E4: a message that cannot be measured stops nothing, and the estimate of the
// request reports it as before.
func TestWarmupLeavesAFailureToTheRequest(t *testing.T) {
	bad := []models.Message{{Role: "assistant", ToolCalls: []models.ToolCall{{ID: "a", Name: "bash", Arguments: jsontext.Value(`{`)}}}}
	request := models.Request{Messages: bad, MaxOutputTokens: 1}
	budget := func() string {
		return fmt.Sprint(request.CheckBudget(models.ModelInfo{ContextTokens: 1000, OutputTokens: 100}))
	}
	before := budget()
	w := startWarmup(bad)
	<-w.done
	if after, tokens := budget(), request.EstimatedTokens(); after != before || tokens != ^uint(0) {
		t.Fatal(before, after, tokens)
	}
}

// E6: a compaction while the pass runs has the same result. Run with -race.
func TestCompactionBesideTheWarmup(t *testing.T) {
	app := compactionApp(t, false, []string{summaryReply("The old task is complete.", "end_turn", false)}, twoInteractions()...)
	app.warm = startWarmup(warmHistory(2000))
	outcome, _, err := compact(t, app)
	if err != nil || !outcome.Compacted || countRecords(app, "context_checkpoint") != 1 {
		t.Fatal(outcome, err)
	}
	app.warm.stop()
}

// E5: no message starts no pass, and one message is done.
func TestWarmupWithFewMessages(t *testing.T) {
	if w := startWarmup(nil); w.done != nil {
		t.Fatal("a pass for nothing")
	} else {
		w.stop()
	}
	w := startWarmup([]models.Message{models.UserMessage("one")})
	<-w.done
	w.stop()
}

// A resume starts the pass. A new session does not.
func TestResumeStartsTheWarmup(t *testing.T) {
	app := compactionApp(t, false, nil, said("user", "old task"), said("assistant", "old answer"))
	if app.warm.done != nil {
		t.Fatal("a new session started a pass")
	}
	config, id := app.config, app.sessionID
	if err := app.Close(); err != nil {
		t.Fatal(err)
	}
	resumed, err := OpenApplication(config, "", &id)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, resumed)
	if resumed.warm.done == nil {
		t.Fatal("no pass")
	}
	<-resumed.warm.done
}

// The kept digests stay within the limit, and short texts are not kept.
func TestKeptDigestsAreBounded(t *testing.T) {
	forgetDigests()
	short := evidenceDigest("short")
	for i := range 20 {
		text := fmt.Sprint(i, strings.Repeat("x", digestLimit/8))
		if first := evidenceDigest(text); first != evidenceDigest(text) || first == short {
			t.Fatal("digest", i)
		}
		if digests.bytes > digestLimit {
			t.Fatal(digests.bytes)
		}
	}
	if _, ok := digests.values["short"]; ok {
		t.Fatal("kept a short text")
	}
}

func TestPruneMarkerSearch(t *testing.T) {
	for _, text := range []string{"", PruneMarker, "a" + PruneMarker + "b", PruneMarker[1:], "Stale tool output", strings.Repeat("\n", 200)} {
		if hasPruneMarker(text) != strings.Contains(text, PruneMarker) {
			t.Fatalf("%q", text)
		}
	}
}
