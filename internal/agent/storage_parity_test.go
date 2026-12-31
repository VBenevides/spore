package agent

import (
	"encoding/json/jsontext"
	"errors"
	"testing"
)

type rejectRecordStore struct {
	memoryStore
	reject string
}

func (s *rejectRecordStore) Append(record jsontext.Value) error {
	if RecordKind(record) == s.reject {
		return errors.New("injected storage failure")
	}
	return s.memoryStore.Append(record)
}

func TestFailedJournalDoesNotReplaySideEffects(t *testing.T) {
	for _, c := range []struct {
		reject string
		calls  int32
	}{{"tool_intent", 0}, {"tool_outcome", 1}} {
		tool := &testTool{name: "counter", write: true}
		h := newHarness(t, replies(calls(call("one", "counter"))), tool)
		h.turn.Store = &rejectRecordStore{reject: c.reject}
		_, err := h.run(t.Context())
		var storage *StorageError
		if !errors.As(err, &storage) || tool.calls.Load() != c.calls || len(h.provider.Requests()) != 1 {
			t.Error(c.reject, tool.calls.Load(), len(h.provider.Requests()), err)
		}
	}
}
