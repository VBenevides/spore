package harness

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

func slimFixture(t *testing.T, steps []models.Step) (*SlimContext, *models.Scripted, models.Request) {
	t.Helper()
	config := promptFixture(t)
	config.AgentBackend.Preset = agent.SourceSlim
	config.CompactAfterTokens = 1
	config.CompactKeepRecent = 100
	provider := models.NewScripted(steps)
	pass := NativeContext(&config, provider, nil).(*SlimContext)
	request := models.Request{System: "host policy", MaxOutputTokens: 512, Messages: []models.Message{
		models.UserMessage("original instruction"), models.AssistantText(strings.Repeat("completed work ", 1000)),
		models.UserMessage("latest task"), models.AssistantText("current progress"),
	}}
	return pass, provider, request
}

func TestSlimContextPreservesDurableHistoryAndVerifiesPrefix(t *testing.T) {
	pass, provider, request := slimFixture(t, []models.Step{{Reply: models.Reply{Text: "summary", Usage: models.Usage{InputTokens: 12, OutputTokens: 4}}}})
	before := string(mustJSON(request))
	result, usage, err := pass.Prepare(context.Background(), request, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if string(mustJSON(result)) != before || string(mustJSON(request)) != before {
		t.Fatal("durable request changed")
	}
	if len(usage) != 1 || usage[0].InputTokens != 12 {
		t.Fatal("missing summary usage")
	}
	view, err := pass.ModelView(request)
	if err != nil {
		t.Fatal(err)
	}
	if jsonEqual(mustJSON(view.Messages), mustJSON(request.Messages)) || !strings.Contains(view.Messages[0].Text, "\nsummary\n</summary>") {
		t.Fatal("summary projection missing")
	}
	extended := cloneRequestMessages(request)
	extended.Messages = append(extended.Messages, models.UserMessage("new turn"))
	projection, err := pass.ModelView(extended)
	if err != nil {
		t.Fatal(err)
	}
	if projection.Messages[len(projection.Messages)-1].Text != "new turn" {
		t.Fatal("live suffix lost")
	}
	// Returned slices and nested data must not change the stored projection.
	view.Messages[0].Text = "tampered"
	again, err := pass.ModelView(request)
	if err != nil || again.Messages[0].Text == "tampered" {
		t.Fatal("mutable projection leaked")
	}
	altered := cloneRequestMessages(request)
	altered.Messages[1].Text = "altered durable history"
	if _, err := pass.ModelView(altered); err == nil {
		t.Fatal("history mismatch accepted")
	}
	if _, err := pass.ModelView(models.Request{Messages: request.Messages[:1]}); err == nil {
		t.Fatal("short history accepted")
	}
	if err := provider.AssertFinished(); err != nil {
		t.Fatal(err)
	}
	if pass.BackgroundCompactionIsDurable() {
		t.Fatal("slim projection marked durable")
	}
}

func TestSlimContextFailureAndNoRecovery(t *testing.T) {
	for _, cancelled := range []bool{false, true} {
		failure := "offline"
		pass, _, request := slimFixture(t, []models.Step{{Error: &failure}})
		ctx, cancel := context.WithCancel(context.Background())
		if cancelled {
			cancel()
		}
		result, _, err := pass.Recover(ctx, request, nil, nil)
		cancel()
		if err == nil || result != nil {
			t.Fatal("summary failure accepted")
		}
		if cancelled && !errors.Is(err, models.ErrCancelled) {
			t.Fatal(err)
		}
		view, err := pass.ModelView(request)
		if err != nil || !jsonEqual(mustJSON(view), mustJSON(request)) {
			t.Fatal("view changed after failure")
		}
	}
	pass, provider, _ := slimFixture(t, nil)
	request := models.Request{MaxOutputTokens: 512, Messages: []models.Message{models.UserMessage("only task")}}
	result, _, err := pass.Recover(context.Background(), request, nil, nil)
	if err != nil || result != nil || len(provider.Requests()) != 0 {
		t.Fatal("invented recoverable context")
	}
}

func TestSlimContextBackgroundCommitAndConcurrentViews(t *testing.T) {
	pass, _, request := slimFixture(t, []models.Step{{Reply: models.Reply{Text: "background summary"}}})
	request.Messages = append(request.Messages, models.UserMessage("live interaction"))
	job := pass.StartBackgroundCompaction(context.Background(), request, nil, 4, nil)
	if job == nil {
		t.Fatal("background compaction not started")
	}
	result := job.Wait()
	if result.Err != nil || result.Prepared == nil {
		t.Fatal(result.Err)
	}
	before, err := pass.ModelView(request)
	if err != nil || !jsonEqual(mustJSON(before), mustJSON(request)) {
		t.Fatal("uncommitted summary changed view")
	}
	live := append(cloneContextMessages(request.Messages), models.AssistantText("new live work"))
	if err := pass.CommitEphemeralCompaction(*result.Prepared, live, 4); err != nil {
		t.Fatal(err)
	}
	var group sync.WaitGroup
	for range 8 {
		group.Go(func() {
			view, err := pass.ModelView(models.Request{Messages: live})
			if err != nil {
				t.Error(err)
				return
			}
			if view.Messages[len(view.Messages)-1].Text != "new live work" {
				t.Error("live suffix lost")
			}
			view.Messages[0].Text = "private mutation"
		})
	}
	group.Wait()
	if err := pass.CommitEphemeralCompaction(*result.Prepared, live, len(live)+1); err == nil {
		t.Fatal("out of range commit accepted")
	}
}
