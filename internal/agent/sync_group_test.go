package agent

import (
	"context"
	"errors"
	"slices"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

// groupStore is a memory journal that shares syncs like a session.
type groupStore struct {
	memoryStore
	synced, syncs, deferred int
	syncError               error
}

func (s *groupStore) Sync() error {
	if s.syncError != nil {
		return s.syncError
	}
	if s.synced < len(s.records) {
		s.synced, s.syncs = len(s.records), s.syncs+1
	}
	return nil
}

func (s *groupStore) DeferSync() func() error {
	s.deferred++
	return func() error {
		s.deferred--
		return s.Sync()
	}
}

// unsynced lists the record types that a power loss could remove.
func (s *groupStore) unsynced() []string {
	var out []string
	for _, record := range s.records[s.synced:] {
		out = append(out, RecordKind(record))
	}
	return out
}

func groupHarness(t *testing.T, tool *testTool) (*harness, *groupStore) {
	t.Helper()
	h := newHarness(t, replies(calls(call("1", tool.name)), text("done")), tool)
	store := &groupStore{}
	h.turn.Store = store
	return h, store
}

// E3: the call records are durable before a tool that changes state starts.
func TestSideEffectToolStartsAfterADurableCallRecord(t *testing.T) {
	tool := &testTool{name: "change", write: true}
	h, store := groupHarness(t, tool)
	var waiting, seen []string
	tool.run = func(context.Context, string) (string, error) {
		waiting = store.unsynced()
		for _, record := range store.records[:store.synced] {
			seen = append(seen, RecordKind(record))
		}
		return "changed", nil
	}
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if len(waiting) != 0 || !slices.Contains(seen, "tool_intent") {
		t.Fatal("not durable at tool start", waiting, seen)
	}
	// The turn end makes the rest durable: two syncs for the whole turn.
	if len(store.unsynced()) != 0 || store.syncs != 2 || store.deferred != 0 {
		t.Fatal("turn end", store.unsynced(), store.syncs, store.deferred)
	}
}

func TestReadOnlyToolSharesTheTurnSync(t *testing.T) {
	h, store := groupHarness(t, &testTool{name: "look", parallel: true})
	if _, err := h.run(t.Context()); err != nil {
		t.Fatal(err)
	}
	if len(store.unsynced()) != 0 || store.syncs != 1 || store.deferred != 0 {
		t.Fatal(store.unsynced(), store.syncs, store.deferred)
	}
}

// E2: a failed sync stops a tool before it starts, and fails the turn.
func TestFailedSyncStopsTheToolAndTheTurn(t *testing.T) {
	failure := errors.New("sync failed")
	tool := &testTool{name: "change", write: true}
	h, store := groupHarness(t, tool)
	store.syncError = failure
	if _, err := h.run(t.Context()); !errors.Is(err, failure) || tool.calls.Load() != 0 {
		t.Fatal("tool ran", err, tool.calls.Load())
	}

	h = newHarness(t, []models.Step{{Reply: text("answer")}})
	h.turn.Store = &groupStore{syncError: failure}
	answer, err := h.run(t.Context())
	var final *FinalizationError
	if answer != "" || !errors.As(err, &final) || !errors.Is(err, failure) {
		t.Fatal("turn succeeded", answer, err)
	}
}
