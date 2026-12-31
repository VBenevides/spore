package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// sameAsAReload compares a session with a new reading of its journal.
func sameAsAReload(t *testing.T, session *Session, path string) {
	t.Helper()
	got, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	records := session.Records()
	want := readResults(t, records, session.Archive())
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reopened)
	reloaded, err := reopened.History()
	if err != nil || !reflect.DeepEqual(got, reloaded) {
		t.Fatal("history differs from a reload", err)
	}
	if session.Archive() == nil && want != readResults(t, reopened.Records(), nil) {
		t.Fatal("results differ from a reload")
	}
}

// E1: no record and one record.
func TestParsedRecordsBoundaries(t *testing.T) {
	for _, records := range [][]jsontext.Value{nil, {jsontext.Value(said("user", "one"))}} {
		parsed := parseSessionRecords(records)
		messages, err := restoreWithMetadata(parsed, nil)
		if err != nil || len(messages) != len(records) || parsed.decodes != len(records) {
			t.Fatal(len(records), messages, err, parsed.decodes)
		}
	}
}

// E2: unknown kinds and malformed messages keep their results and error text.
// The golden test compares all of them with the parser without a cache.
func TestMalformedRecordKeepsItsError(t *testing.T) {
	parsed := parseSessionRecords(goldenSets()["bad message"])
	_, _, want := parsed.message(2)
	for range 2 {
		if _, present, err := parsed.message(2); !present || err == nil || err.Error() != want.Error() {
			t.Fatal(present, err)
		}
	}
	if parsed.decodes != 1 {
		t.Fatal("decoded again", parsed.decodes)
	}
}

// E2: more record types than the header table holds keep their kinds.
func TestManyRecordTypesKeepTheirKinds(t *testing.T) {
	var records []jsontext.Value
	for n := range 600 {
		records = append(records, jsontext.Value(`{"type":"kind`+strconv.Itoa(n)+`"}`))
	}
	parsed := parseSessionRecords(records)
	for n := range records {
		if parsed.kind(n) != "kind"+strconv.Itoa(n) {
			t.Fatal(n, parsed.kind(n))
		}
	}
}

// E3: each stub gives the message of its original record.
func TestParsedStubsMatchTheOriginals(t *testing.T) {
	session := openStubbed(t, largeJournal(t, t.TempDir(), "Parsed03"))
	records, archive := session.Records(), session.Archive()
	parsed := parseSessionRecords(records)
	original, err := archive.Read(0, archive.Archived())
	if err != nil {
		t.Fatal(err)
	}
	full := parseSessionRecords(original)
	stubs := 0
	for index := range original {
		if !matchesKind(parsed.kind(index), "message", "tool_outcome") || !parsed.isStub(index) {
			continue
		}
		stubs++
		got, err := parsed.original(index, archive, errMissingMessage)
		want, _, wantErr := full.message(index)
		if err != nil || wantErr != nil || !reflect.DeepEqual(got, want) {
			t.Fatal(index, err, wantErr)
		}
	}
	if stubs == 0 {
		t.Fatal("no stubs")
	}
}

// E4: rollover, compaction, a rewind marker and a session switch leave no old
// parsed value behind.
func TestParsedRecordsFollowReplacedRecords(t *testing.T) {
	state := t.TempDir()
	session, path := newSyncSession(t)
	appendRecords(t, session, said("user", "first"), said("assistant", "answer"))
	if _, err := session.History(); err != nil {
		t.Fatal(err)
	}
	// A rollover replaces the file and the records.
	large := `{"type":"reasoning","text":"` + strings.Repeat("a", 1<<20) + `"}`
	for range journalLimit>>20 + 2 {
		appendRecords(t, session, large)
	}
	appendRecords(t, session, said("user", "after rollover"))
	sameAsAReload(t, session, path)

	// Compaction and a withdrawn prompt change which messages count.
	compacted := openStubbed(t, largeJournal(t, state, "Parsed04"))
	before, err := compacted.History()
	if err != nil {
		t.Fatal(err)
	}
	appendRecords(t, compacted, said("user", "withdrawn"),
		`{"type":"prompt_withdrawn","prompt_id":`+strconv.Itoa(compacted.RecordCount()+1)+`}`)
	after, err := compacted.History()
	if err != nil || !reflect.DeepEqual(before, after) {
		t.Fatal("withdrawn prompt stays in the history", err, len(before), len(after))
	}

	// Another session gives its own messages.
	other, otherPath := newSyncSession(t)
	appendRecords(t, other, said("user", "other session"))
	history, err := other.History()
	if err != nil || len(history) != 1 || history[0].Text != "other session" {
		t.Fatal(history, err)
	}
	sameAsAReload(t, other, otherPath)
}

// E5: a change to a returned message does not reach the cache.
func TestParsedMessageCopiesAreIndependent(t *testing.T) {
	record := jsontext.Value(`{"type":"message","message":{"role":"assistant","text":"a","tool_calls":[{"id":"c","name":"n","arguments":{"k":1}}],"tool_call_id":"c","images":[{"media_type":"image/png","data":"d","source":"s"}],"provider_data":{"p":1}}}`)
	parsed := parseSessionRecords([]jsontext.Value{record})
	want, _, err := parsed.message(0)
	if err != nil {
		t.Fatal(err)
	}
	changed, _, _ := parsed.message(0)
	appendSteeringText(&changed, "more")
	changed.ToolCalls[0].ID = "x"
	changed.ToolCalls[0].Arguments[1] = 'z'
	*changed.ToolCallID = "x"
	*changed.Images[0].Source = "x"
	changed.Images[0].Data = ""
	changed.ProviderData[1] = 'z'
	again, _, _ := parsed.message(0)
	if !reflect.DeepEqual(again, want) || parsed.decodes != 1 {
		t.Fatalf("cache changed: %+v", again)
	}

	session, _ := newSyncSession(t)
	appendRecords(t, session, said("user", "kept"))
	first, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	appendSteeringText(&first[0], "more")
	second, err := session.History()
	if err != nil || second[0].Text != "kept" {
		t.Fatal(second, err)
	}
}

// E6: history reads run while records are appended. Run with -race.
func TestHistoryReadsWhileAppending(t *testing.T) {
	session, path := newSyncSession(t)
	appendRecords(t, session, said("user", "start"))
	handle := session.Handle()
	var work sync.WaitGroup
	work.Go(func() {
		for n := range 50 {
			if err := handle.Append(jsontext.Value(said("user", strconv.Itoa(n)))); err != nil {
				t.Error(err)
			}
		}
	})
	work.Go(func() {
		for range 50 {
			if _, err := session.History(); err != nil {
				t.Error(err)
			}
		}
	})
	work.Wait()
	session.SyncExternal()
	history, err := session.History()
	if err != nil || len(history) != 51 {
		t.Fatal(len(history), err)
	}
	sameAsAReload(t, session, path)
}

// E7: the parsed values are released with the reading. The stubbed history
// still keeps no archived tool output.
func TestParsedRecordsKeepNoArchivedBodies(t *testing.T) {
	session := openStubbed(t, largeJournal(t, t.TempDir(), "Parsed07"))
	if _, err := session.History(); err != nil {
		t.Fatal(err)
	}
	archived := session.Archive().Archived()
	held := 0
	for _, record := range session.Records()[:archived] {
		held += len(record)
	}
	if held > archived*512 {
		t.Fatal("archived records hold bodies", held, archived)
	}
	total := 0
	for _, message := range session.cache.view.messages {
		total += len(message.Text)
	}
	info, err := os.Stat(session.Path())
	if err != nil || total >= int(info.Size())/2 {
		t.Fatal("history holds archived output", total, err)
	}
}

// E8: opening, reading and closing a journal changes no byte.
func TestReadingKeepsTheJournalBytes(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Parsed08")
	before, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, open := range []func(string) (*Session, error){OpenSessionActive, OpenSession} {
		session, err := open(filepath.Clean(path))
		if err != nil {
			t.Fatal(err)
		}
		if _, err := session.History(); err != nil {
			t.Fatal(err)
		}
		if err := session.Close(); err != nil {
			t.Fatal(err)
		}
	}
	after, err := os.ReadFile(path)
	if err != nil || !bytes.Equal(before, after) {
		t.Fatal("journal changed", err, len(before), len(after))
	}
}
