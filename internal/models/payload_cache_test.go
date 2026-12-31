package models

import (
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"
	"testing"
)

// emptyCache gives the test its own cache.
func emptyCache(t testing.TB) *payloadCache {
	t.Helper()
	previous := payloadItems
	payloadItems = &payloadCache{}
	t.Cleanup(func() { payloadItems = previous })
	return payloadItems
}

// fresh encodes request without any kept form.
func fresh(t testing.TB, p *HTTPProvider, request Request) string {
	t.Helper()
	kept := payloadItems
	defer func() { payloadItems = kept }()
	payloadItems = &payloadCache{}
	return payloadBytes(t, p, request)
}

func sameAsFresh(t testing.TB, p *HTTPProvider, messages []Message) string {
	t.Helper()
	got := payloadBytes(t, p, payloadRequest(messages))
	if want := fresh(t, p, payloadRequest(messages)); got != want {
		t.Fatalf("kept form differs\n%s\n%s", got, want)
	}
	return got
}

// A request encodes only the messages that are new.
func TestPayloadEncodesOnlyNewMessages(t *testing.T) {
	for name, p := range payloadRoutes(t) {
		cache := emptyCache(t)
		history := payloadHistory()
		sameAsFresh(t, p, history)
		before := cache.misses
		sameAsFresh(t, p, append(history, AssistantText("new reply"), UserMessage("new prompt")))
		// Anthropic builds the last message outside the cache.
		if misses := cache.misses - before; misses < 1 || misses > 2 {
			t.Fatal(name, misses)
		}
	}
}

// E1: a message that changes after it was encoded gets a new form.
func TestPayloadSeesAChangedMessage(t *testing.T) {
	for name, p := range payloadRoutes(t) {
		emptyCache(t)
		history := payloadHistory()
		old := sameAsFresh(t, p, history)
		appendix := "\n\nsteered"
		history[0].Text += appendix
		// Arguments and provider data change in place.
		history[1].ToolCalls[0].Arguments[5] = '9'
		copy(history[1].ProviderData[strings.Index(string(history[1].ProviderData), "because"):], "another")
		history[2].Text, history[3].IsError = "other data", false
		if sameAsFresh(t, p, history) == old {
			t.Fatal(name, "bytes did not change")
		}
	}
}

// E2: the provider, model and route settings change on one history.
func TestPayloadFollowsTheRoute(t *testing.T) {
	emptyCache(t)
	routes := payloadRoutes(t)
	history := payloadHistory()
	for range 2 {
		for _, name := range slices.Sorted(maps.Keys(routes)) {
			sameAsFresh(t, routes[name], history)
		}
	}
	p := routes["openai responses"]
	p.model.ID = "gpt-other"
	sameAsFresh(t, p, history)
	chat := routes["compatible pi"]
	chat.NoReasoningReplay = true
	sameAsFresh(t, chat, history)
}

// E3: the cache marker moves with the last message and leaves none behind.
func TestPayloadKeepsOneMovingCacheMarker(t *testing.T) {
	for _, name := range []string{"anthropic", "claude"} {
		emptyCache(t)
		p := payloadRoutes(t)[name]
		messages := []Message{UserMessage("turn 0")}
		for turn := range 4 {
			body := sameAsFresh(t, p, messages)
			if count := strings.Count(body, `"cache_control"`); count != 2 {
				t.Fatal(name, turn, count, body)
			}
			messages = append(messages, AssistantText(fmt.Sprint("reply ", turn)), UserMessage(fmt.Sprint("turn ", turn+1)))
		}
	}
}

// E4: images and provider data give equal bytes, and images are not kept.
func TestPayloadKeepsNoImage(t *testing.T) {
	for name, p := range payloadRoutes(t) {
		cache := emptyCache(t)
		sameAsFresh(t, p, imageHistory())
		sameAsFresh(t, p, imageHistory())
		for key := range cache.entries {
			if strings.Contains(string(cache.entries[key].data), "iVBORw0KGgo=") {
				t.Fatal(name, "kept an image")
			}
		}
		sameAsFresh(t, p, payloadHistory())
		sameAsFresh(t, p, payloadHistory())
	}
}

// E5: a compaction, a rewind and another session replace the history.
func TestPayloadFollowsAReplacedHistory(t *testing.T) {
	for _, p := range payloadRoutes(t) {
		emptyCache(t)
		history := payloadHistory()
		sameAsFresh(t, p, history)
		sameAsFresh(t, p, append([]Message{UserMessage("summary of earlier work")}, history[5:]...))
		sameAsFresh(t, p, history[:3])
		sameAsFresh(t, p, []Message{UserMessage("another session"), AssistantText("done")})
	}
}

// E6: no message and one message.
func TestPayloadWithFewMessages(t *testing.T) {
	for _, p := range payloadRoutes(t) {
		emptyCache(t)
		sameAsFresh(t, p, nil)
		sameAsFresh(t, p, []Message{UserMessage("one")})
		sameAsFresh(t, p, []Message{AssistantText("")})
		sameAsFresh(t, p, []Message{AssistantText("")})
	}
}

// E7: builds run at the same time. Run with -race.
func TestPayloadBuildsRunTogether(t *testing.T) {
	routes := payloadRoutes(t)
	want := map[string]string{}
	for name, p := range routes {
		want[name] = fresh(t, p, payloadRequest(payloadHistory()))
	}
	emptyCache(t)
	var work sync.WaitGroup
	for name, p := range routes {
		for range 2 {
			work.Go(func() {
				for range 20 {
					if got := payloadBytes(t, p, payloadRequest(payloadHistory())); got != want[name] {
						t.Error(name, got)
						return
					}
				}
			})
		}
	}
	work.Wait()
}

// E8: a history above the limit gives equal bytes, and the cache stays small.
// Unused entries make room again.
func TestPayloadCacheStaysWithinTheLimit(t *testing.T) {
	cache := emptyCache(t)
	p := payloadRoutes(t)["compatible"]
	var large []Message
	for i := range 12 {
		large = append(large, UserMessage(fmt.Sprint(i, strings.Repeat("a", payloadCacheLimit/8))))
	}
	for range 2 {
		sameAsFresh(t, p, large)
		if cache.size > payloadCacheLimit || len(cache.entries) == 0 {
			t.Fatal(cache.size, len(cache.entries))
		}
	}
	other := []Message{UserMessage("small"), AssistantText(strings.Repeat("b", payloadCacheLimit/8))}
	for range payloadCacheAge + 2 {
		sameAsFresh(t, p, other)
	}
	before := cache.misses
	sameAsFresh(t, p, other)
	if cache.misses != before || cache.size > payloadCacheLimit {
		t.Fatal("unused entries stay", cache.misses-before, cache.size)
	}
}
