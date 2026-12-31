package harness

import (
	"context"
	"errors"
	"runtime"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func TestBackgroundCompactionDefersStateUntilCommit(t *testing.T) {
	provider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "background summary", Usage: models.Usage{InputTokens: 12}}}})
	manager := NewContextManager(provider).WithCompactAfterTokens(1)
	request := compactionFixture()
	original := string(mustJSON(request))
	job := manager.StartBackgroundCompaction(context.Background(), request, nil, 2, nil)
	if job == nil {
		t.Fatal("no background job")
	}
	result := job.Wait()
	if result.Err != nil || result.Prepared == nil || result.Prepared.Summary != "background summary" {
		t.Fatal(result.Err)
	}
	if manager.CarriedSummary() != nil || string(mustJSON(request)) != original {
		t.Fatal("background work mutated live state")
	}
	if len(result.Usage) != 1 || len(result.Prepared.Prefix) != 2 {
		t.Fatal("missing summary usage or preserved user")
	}
	manager.CommitCompactionSummary(result.Prepared.Summary)
	if summary := manager.CarriedSummary(); summary == nil || *summary != "background summary" {
		t.Fatal("summary not committed")
	}
}

func TestBackgroundCompactionContainsProviderPanic(t *testing.T) {
	baseline := runtime.NumGoroutine()
	panicText := "sensitive provider panic text"
	for range 16 {
		provider := models.NewScripted([]models.Step{{Panic: &panicText}})
		manager := NewContextManager(provider).WithCompactAfterTokens(1)
		job := manager.StartBackgroundCompaction(context.Background(), compactionFixture(), nil, 2, nil)
		if job == nil {
			t.Fatal("no background job")
		}
		result := job.Wait()
		if result.Err == nil || result.Prepared != nil || result.Err.Error() == panicText {
			t.Fatal("provider panic escaped")
		}
		slim, _, request := slimFixture(t, []models.Step{{Panic: &panicText}})
		request.Messages = append(request.Messages, models.UserMessage("live"))
		slimJob := slim.StartBackgroundCompaction(context.Background(), request, nil, 4, nil)
		if slimJob == nil {
			t.Fatal("no slim background job")
		}
		slimResult := slimJob.Wait()
		if slimResult.Err == nil || slimResult.Prepared != nil {
			t.Fatal("slim panic escaped")
		}
	}
	if after := runtime.NumGoroutine(); after > baseline+4 {
		t.Fatalf("summary drain goroutines leaked: before %d after %d", baseline, after)
	}
}

type cancelAfterSummary struct {
	*models.Scripted
	cancel context.CancelFunc
}

func (p *cancelAfterSummary) Stream(context.Context, models.Request, chan<- models.Event) (models.Reply, error) {
	p.cancel()
	return models.Reply{Text: "late summary", Usage: models.Usage{InputTokens: 12}}, nil
}

func TestCancellationAfterSummaryKeepsPriorState(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	provider := &cancelAfterSummary{models.NewScripted(nil), cancel}
	manager := NewContextManager(provider)
	manager.CompactNext()
	manager.SetCarriedSummary("prior summary")
	request := compactionFixture()
	original := string(mustJSON(request))
	_, usage, err := manager.Prepare(ctx, request, nil, nil)
	if !errors.Is(err, models.ErrCancelled) {
		t.Fatal(err)
	}
	if summary := manager.CarriedSummary(); summary == nil || *summary != "prior summary" {
		t.Fatal("cancelled summary overwrote prior state")
	}
	if len(usage) != 1 || string(mustJSON(request)) != original {
		t.Fatal("lost usage or changed history")
	}
}
