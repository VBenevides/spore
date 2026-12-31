package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func idleSession(t *testing.T, records ...string) (*Session, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "Idle0001.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, session) })
	appendRecords(t, session, records...)
	return session, path
}

func appendRecords(t *testing.T, session *Session, records ...string) {
	t.Helper()
	for _, record := range records {
		if err := session.Append(jsontext.Value(record)); err != nil {
			t.Fatal(err)
		}
	}
}

func said(role, text string) string {
	return fmt.Sprintf(`{"type":"message","message":{"role":%q,"text":%q}}`, role, text)
}

func idleCheckpoint(through, activeFrom int) string {
	return fmt.Sprintf(`{"type":"context_checkpoint","through":%d,"active_from":%d,"summary":"summary %d"}`, through, activeFrom, through)
}

// archiveNow archives and checks that the journal and the context stay.
func archiveNow(t *testing.T, session *Session, path string, archived int) {
	t.Helper()
	before, _ := os.ReadFile(path)
	history, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	count := session.RecordCount()
	if ok, err := session.ArchiveIdle(); err != nil || !ok {
		t.Fatal("archive", ok, err)
	}
	after, _ := os.ReadFile(path)
	kept, err := session.History()
	if err != nil || !reflect.DeepEqual(kept, history) || !bytes.Equal(before, after) || session.RecordCount() != count {
		t.Fatal("changed journal or context", err)
	}
	if got := session.Archive().Archived(); got != archived {
		t.Fatal("archived", got)
	}
	if ok, err := session.ArchiveIdle(); err != nil || ok {
		t.Fatal("repeated", ok, err)
	}
}

func TestNewCheckpointsMoveTheIdleBoundary(t *testing.T) {
	session, path := idleSession(t, said("user", strings.Repeat("u", 100_000)),
		said("assistant", strings.Repeat("a", 100_000)), said("user", "active"))
	if ok, err := session.ArchiveIdle(); err != nil || ok {
		t.Fatal("archived without a checkpoint", ok, err)
	}
	appendRecords(t, session, idleCheckpoint(1, 3))
	archiveNow(t, session, path, 2)
	for i, record := range session.Records()[:3] {
		if small := len(record) < 1_000; i < 2 && !small {
			t.Fatal("kept the body of record", i)
		}
		if recordIsStub(record) != (i < 2) {
			t.Fatal("incorrect archived boundary", i)
		}
	}
	appendRecords(t, session, said("assistant", "answer"), said("user", "next prompt"), idleCheckpoint(3, 6))
	archiveNow(t, session, path, 5)
	if !recordIsStub(session.Records()[2]) {
		t.Fatal("newly archived prompt kept its body")
	}
	full, err := session.FullRecords()
	if err != nil {
		t.Fatal(err)
	}
	restored, err := Restore(full)
	history, _ := session.History()
	if err != nil || !reflect.DeepEqual(restored, history) {
		t.Fatal("full records differ", err)
	}
}

func TestExternalRecordsGetOneOffset(t *testing.T) {
	session, path := idleSession(t)
	handle := session.Handle()
	records := []string{said("user", "external prompt"), said("assistant", "external reply"), said("user", "active prompt"), idleCheckpoint(1, 3)}
	for _, record := range records {
		if err := handle.Append(jsontext.Value(record)); err != nil {
			t.Fatal(err)
		}
	}
	session.SyncExternal()
	session.SyncExternal()
	originals, err := session.FullRecords()
	must(t, err)
	archiveNow(t, session, path, 2)
	for start := range 2 {
		part, err := session.Archive().Read(start, start+1)
		must(t, err)
		if !reflect.DeepEqual(part, originals[start:start+1]) {
			t.Fatal("archive offset differs", start)
		}
	}
	full, err := session.FullRecords()
	if err != nil || !reflect.DeepEqual(full, originals) || len(full) != 4 {
		t.Fatal("records differ", err, len(full))
	}
}

func TestInvalidCheckpointKeepsTheOriginal(t *testing.T) {
	session, path := idleSession(t, said("user", "first"), said("assistant", "reply"), said("user", "second"), idleCheckpoint(2, 3))
	records, err := session.FullRecords()
	must(t, err)
	before, err := os.ReadFile(path)
	must(t, err)
	if ok, err := session.ArchiveIdle(); err == nil || ok {
		t.Fatal("accepted an invalid prompt boundary", ok, err)
	}
	after, err := os.ReadFile(path)
	must(t, err)
	if session.Archive() != nil || !bytes.Equal(before, after) || !reflect.DeepEqual(session.Records(), records) {
		t.Fatal("changed the session")
	}
}

func TestArchivedMetadataMatchesAFullScan(t *testing.T) {
	session, path := idleSession(t, said("user", "first"), said("assistant", "reply"), said("user", "second"),
		`{"type":"context_checkpoint","through":1,"active_from":3,"summary":"summary","context_tokens":42}`,
		`{"type":"btw_message","prompt":"side question","reply":"side answer"}`,
		`{"type":"page_favorite","prompt_id":1,"favorite":true}`,
		`{"type":"interaction_timing","prompt_id":1,"elapsed_ms":27,"status":"completed"}`,
		`{"type":"usage","usage":{"input_tokens":20,"output_tokens":3,"cache_read_tokens":2,"cache_write_tokens":1}}`)
	full, _ := session.FullRecords()
	archiveNow(t, session, path, 2)
	indexed := IndexPagesWithArchive(session.Records(), session.Archive())
	if !reflect.DeepEqual(indexed, IndexPages(full)) || len(indexed) != 3 || !indexed[0].Favorite || !indexed[2].Detached {
		t.Fatalf("pages: %+v", indexed)
	}
	if !reflect.DeepEqual(PageBounds(session.Records()), PageBounds(full)) {
		t.Fatal("bounds differ")
	}
	if elapsed, ok, err := ElapsedMS(session.Records(), 1); err != nil || !ok || elapsed != 27 {
		t.Fatal("timing", elapsed, ok, err)
	}
	input, output, read, write := session.UsageTotals()
	if input != 20 || output != 3 || read != 2 || write != 1 {
		t.Fatal("usage", input, output, read, write)
	}
	if tokens, estimated, ok := session.LastContextSize(); !ok || estimated || tokens != 23 {
		t.Fatal("context size", tokens, estimated, ok)
	}

	appendRecords(t, session, fmt.Sprintf(`{"type":"context_checkpoint_reset","through":%d}`, session.RecordCount()))
	full, _ = session.FullRecords()
	testutil.Close(t, session)
	reset, err := OpenSessionActive(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reset)
	history, _ := reset.History()
	restored, _ := Restore(full)
	if reset.Archive() != nil || !reflect.DeepEqual(history, restored) || !reflect.DeepEqual(IndexPages(reset.Records()), IndexPages(full)) {
		t.Fatal("the reset did not restore the original history")
	}
	if _, _, ok := reset.LastContextSize(); ok {
		t.Fatal("kept a context size after the reset")
	}
	input, output, read, write = reset.UsageTotals()
	if input != 20 || output != 3 || read != 2 || write != 1 {
		t.Fatal("reset changed durable usage", input, output, read, write)
	}
}

func TestCallsStayCompleteWhenArchived(t *testing.T) {
	session, path := idleSession(t, said("user", "prompt"),
		`{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"record-id","name":"read","arguments":{}},{"id":"message-id","name":"read","arguments":{}}]}}`,
		`{"type":"tool_outcome","id":"record-id","message":{"role":"tool","text":"result","tool_call_id":"message-id"}}`,
		said("user", "next"), idleCheckpoint(1, 4))
	if err := session.RequireCompleteCalls(); err != nil {
		t.Fatal(err)
	}
	archiveNow(t, session, path, 3)
	if err := session.RequireCompleteCalls(); err != nil {
		t.Fatal(err)
	}
}
