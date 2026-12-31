package harness

import (
	"crypto/sha256"
	"encoding/json"
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"testing"
)

// readResults is what validation and history return for one record set.
func readResults(t *testing.T, records []jsontext.Value, archive *ArchiveReader) string {
	t.Helper()
	show := func(value any, err error) string {
		data, marshalErr := json.Marshal(value)
		if marshalErr != nil {
			t.Fatal(marshalErr)
		}
		if err != nil {
			return "error: " + err.Error()
		}
		return string(data)
	}
	validate := ValidateMetadataWithArchive(records, archive)
	restored, restoreErr := RestoreWithArchive(records, archive)
	pending, pendingErr := pendingCalls(records)
	uncertain, inspectErr := InspectReconciliation(records)
	var view *historyView
	view, viewErr := buildHistoryView(records, archive)
	var messages any
	var viewPending any
	if view != nil {
		messages, viewPending = view.messages, view.pending
	}
	// json/v2 words an error with "cannot" or with "unable to", by process.
	return strings.ReplaceAll(fmt.Sprintf("validate %v\nrestore %s\npending %s\ninspect %s\nview %s\nviewPending %s\npages %s\n",
		validate, show(restored, restoreErr), show(pending, pendingErr), show(uncertain, inspectErr),
		show(messages, viewErr), show(viewPending, nil), show(IndexPagesWithArchive(records, archive), nil)), "unable to ", "cannot ")
}

func goldenSets() map[string][]jsontext.Value {
	lines := func(values ...string) []jsontext.Value {
		records := []jsontext.Value{jsontext.Value(`{"type":"session","page_context_version":1}`)}
		for _, value := range values {
			records = append(records, jsontext.Value(value))
		}
		return records
	}
	user := `{"type":"message","message":{"role":"user","text":"read it","tool_calls":[],"tool_call_id":null,"provider_data":null}}`
	call := `{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"c1","name":"read","arguments":{"path":"a"}}],"tool_call_id":null,"provider_data":{"k":[1,2]}}}`
	outcome := `{"type":"tool_outcome","id":"c1","message":{"role":"tool","text":"data","tool_calls":[],"tool_call_id":"c1","provider_data":null}}`
	return map[string][]jsontext.Value{
		"empty":        nil,
		"session only": lines(),
		"one message":  lines(user),
		"tool turn":    lines(user, call, `{"type":"tool_intent","id":"c1","name":"read"}`, outcome),
		"interrupted":  lines(user, call, `{"type":"tool_intent","id":"c1","name":"read"}`),
		"unknown kind": lines(user, `{"type":"mystery","message":{"role":"user","text":"x"}}`),
		"bad message":  lines(user, `{"type":"message","message":{"role":"assistant","text":7}}`),
		"no message":   lines(user, `{"type":"message"}`),
		"bad intent":   lines(user, `{"type":"tool_intent","id":5}`),
		"not object":   lines(user, `"text"`),
		"steering":     lines(user, `{"type":"steering","prompt_id":2,"text":"also this"}`),
		"same text":    lines(user, user, `{"type":"interaction_timing","prompt_id":3,"elapsed_ms":1,"status":"completed"}`),
		"duplicate id": lines(user, call, call),
	}
}

// The digests were taken from the parser before records were cached.
var goldenDigests = map[string]string{
	"empty": "92ca7e793169a209", "session only": "92ca7e793169a209", "one message": "61cbaaadfc864790",
	"tool turn": "7a59c1018fffded9", "interrupted": "8ab030aaffff9d9e", "unknown kind": "61cbaaadfc864790",
	"bad message": "b0c0bde68467aade", "no message": "fdfc0483c0e839aa", "bad intent": "ee585e4ceab434bb",
	"not object": "61cbaaadfc864790", "steering": "636a92ab1e8ea404", "same text": "a363dcf0c9913eb8",
	"duplicate id": "f365b3450006c037", "stubbed": "051a159bfe3f41aa",
}

func TestCachedRecordsKeepEveryResult(t *testing.T) {
	for name, records := range goldenSets() {
		got := readResults(t, records, nil)
		if digest := fmt.Sprintf("%x", sha256.Sum256([]byte(got)))[:16]; digest != goldenDigests[name] {
			t.Errorf("%q: %q,\n%s", name, digest, got)
		}
	}
	path := largeJournal(t, t.TempDir(), "Golden01")
	session := openStubbed(t, path)
	got := readResults(t, session.Records(), session.Archive())
	if digest := fmt.Sprintf("%x", sha256.Sum256([]byte(got)))[:16]; digest != goldenDigests["stubbed"] {
		t.Errorf("%q: %q, %d bytes", "stubbed", digest, len(got))
	}
}
