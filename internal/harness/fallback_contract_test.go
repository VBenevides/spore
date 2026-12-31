package harness

import (
	"context"
	"errors"
	"reflect"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func fallbackMocks(outcomes ...providerOutcome) ([]models.Provider, []*atomic.Int32) {
	var mu sync.Mutex
	routes, calls := []models.Provider{}, []*atomic.Int32{}
	for index, outcome := range outcomes {
		route, count := newMockProvider(string(rune('a'+index)), uint(100-index*10), uint(20-index), outcome, true, nil, &mu)
		routes, calls = append(routes, route), append(calls, count)
	}
	return routes, calls
}

func callCounts(calls []*atomic.Int32) []int32 {
	counts := []int32{}
	for _, count := range calls {
		counts = append(counts, count.Load())
	}
	return counts
}

func TestFallbackStaysOnTheSuccessfulRoute(t *testing.T) {
	routes, calls := fallbackMocks(outcomeQuota, outcomeQuota, outcomeQuota, outcomeQuota, outcomeQuota, outcomeQuota, outcomeReply)
	chain, used := quotaFallbackChain(routes)
	for range 2 {
		reply, err := drainEvents(t, chain, emptyRequest())
		if err != nil || reply.Text != "g reply" {
			t.Fatal(reply.Text, err)
		}
	}
	if used.Load() != 6 || !reflect.DeepEqual(callCounts(calls), []int32{1, 1, 1, 1, 1, 1, 2}) {
		t.Fatal(used.Load(), callCounts(calls))
	}
	if model := chain.Model(); model.ContextTokens != 40 || model.OutputTokens != 14 {
		t.Fatal(model)
	}
	// A consumed flag sends the next call to the primary.
	used.Store(0)
	_, err := drainEvents(t, chain, emptyRequest())
	must(t, err)
	if calls[0].Load() != 2 {
		t.Fatal(callCounts(calls))
	}
}

func TestFallbackStopsWithoutAFalseSwitch(t *testing.T) {
	for _, test := range []struct {
		name     string
		outcomes []providerOutcome
		cancel   bool
		kind     models.ErrorKind
		used     uint64
		calls    []int32
	}{
		{"primary success", []providerOutcome{outcomeReply, outcomeReply}, false, 0, 0, []int32{1, 0}},
		{"cancelled", []providerOutcome{outcomeQuota, outcomeReply}, true, models.Quota, 0, []int32{1, 0}},
		{"all exhausted", []providerOutcome{outcomeWrappedQuota, outcomeWrappedQuota, outcomeWrappedQuota, outcomeWrappedQuota},
			false, models.RetryExhausted, 3, []int32{1, 1, 1, 1}},
		{"later failure", []providerOutcome{outcomeQuota, outcomeError, outcomeReply}, false, models.ProviderFailed, 1, []int32{1, 1, 0}},
	} {
		routes, calls := fallbackMocks(test.outcomes...)
		chain, used := quotaFallbackChain(routes)
		ctx, cancel := context.WithCancel(context.Background())
		if test.cancel {
			cancel()
		}
		_, err := chain.Stream(ctx, emptyRequest(), make(chan models.Event, 16))
		cancel()
		var failure *models.Error
		if errors.As(err, &failure) != (test.kind != 0) || failure != nil && failure.Kind != test.kind {
			t.Fatal(test.name, err)
		}
		if used.Load() != test.used || !reflect.DeepEqual(callCounts(calls), test.calls) {
			t.Fatal(test.name, used.Load(), callCounts(calls))
		}
	}
}

func TestFallbackSkipsAnExhaustedProvider(t *testing.T) {
	routes, calls := fallbackMocks(outcomeQuota, outcomeQuota, outcomeReply, outcomeReply)
	chain, used := quotaFallbackChain(routes)
	chain.withProviderIDs([]models.Kind{models.Codex, models.Claude, models.Codex, models.OpenCodeGo}).
		withRoles([]string{"primary", "secondary", "tertiary", "quaternary"})
	medium, maximum := models.EffortMedium, models.EffortMax
	chain.withThinking([]*models.ReasoningEffort{&medium, &medium, &medium, &maximum})
	events := make(chan models.Event, 16)
	reply, err := chain.Stream(context.Background(), emptyRequest(), events)
	close(events)
	if err != nil || reply.Text != "d reply" || calls[2].Load() != 0 || used.Load() != 3 {
		t.Fatal(reply.Text, err, callCounts(calls), used.Load())
	}
	var last models.RouteEvent
	for event := range events {
		if route, ok := event.(models.RouteEvent); ok {
			last = route
		}
	}
	if last.Model != "d" || last.Role == nil || *last.Role != "quaternary" || last.Thinking == nil || *last.Thinking != maximum {
		t.Fatal(last)
	}
}

func TestFallbackSendsTheSameRequestToEachRoute(t *testing.T) {
	var mu sync.Mutex
	var first, second []models.Request
	primary, _ := newMockProvider("primary", 1000, 20, outcomeQuota, true, &first, &mu)
	secondary, _ := newMockProvider("secondary", 1000, 20, outcomeReply, true, &second, &mu)
	chain, _ := quotaFallbackChain([]models.Provider{primary, secondary})
	image, err := models.NewImagePart("image/png", []byte("\x89PNG\r\n\x1a\n"), nil)
	must(t, err)
	request := testProviderRequest()
	request.Messages[0].Images = []models.ImagePart{image}
	if info := chain.Model(); info.ID != "primary" || info.ContextTokens != 1000 || info.OutputTokens != 20 || !info.Tools {
		t.Fatal(info)
	}
	_, err = drainEvents(t, chain, request)
	must(t, err)
	if len(first) != 1 || len(second) != 1 || !reflect.DeepEqual(first[0], second[0]) || !second[0].HasImages() {
		t.Fatal(first, second)
	}
}

func emptyRequest() models.Request { return models.Request{System: "test", MaxOutputTokens: 16} }
