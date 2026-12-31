package harness

import (
	"encoding/json/jsontext"
	"os"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

// loadedSession is a session in a state directory with two interactions.
func loadedSession(t *testing.T, records ...string) (*Session, string, string) {
	t.Helper()
	state := t.TempDir()
	session, path := newTestSession(t, state, "Loaded01", "/work")
	t.Cleanup(func() { testutil.Close(t, session) })
	appendRecords(t, session, records...)
	return session, state, path
}

var loadedTurns = []string{
	said("user", "first"), said("assistant", "one"), said("user", "second"), said("assistant", "two"),
}

func readerFor(session *Session) *HistoryReader {
	return &HistoryReader{Loaded: session.loadedRecords}
}

// sameReplies compares each page and favorite reply with a disk-only reader.
func sameReplies(t *testing.T, reader *HistoryReader, state string) {
	t.Helper()
	var disk HistoryReader
	for _, direction := range []int8{0, -1, 1} {
		for index := range uint(4) {
			got, gotErr := reader.Read(state, "Loaded01", &index, direction, 0, false)
			want, wantErr := disk.Read(state, "Loaded01", &index, direction, 0, false)
			if !reflect.DeepEqual(got, want) || errorText(gotErr) != errorText(wantErr) {
				t.Fatal(direction, index, got, gotErr, want, wantErr)
			}
		}
	}
	got, gotErr := reader.Favorite(state, "Loaded01", nil, -1)
	want, wantErr := disk.Favorite(state, "Loaded01", nil, -1)
	if !reflect.DeepEqual(got, want) || errorText(gotErr) != errorText(wantErr) {
		t.Fatal(got, gotErr, want, wantErr)
	}
}

func latestText(t *testing.T, reader *HistoryReader, state string) string {
	t.Helper()
	page, err := reader.Read(state, "Loaded01", nil, 0, 0, true)
	if err != nil {
		t.Fatal(err)
	}
	return string(mustJSON(page))
}

// A resume loads the journal once: the first history read uses the records of
// the session.
func TestResumeLoadsTheJournalOnce(t *testing.T) {
	app := liveApp(t, func(c *Config) { c.Mode = policy.ModeExec })
	id, config := app.SessionID(), app.config
	appendRecords(t, app.session, loadedTurns...)
	if err := app.Close(); err != nil {
		t.Fatal(err)
	}
	resumed, err := OpenApplication(config, "", &id)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, resumed)
	reader := &HistoryReader{Loaded: resumed.LoadedRecords}
	page, err := reader.Read(config.StateDir, id, nil, 0, 0, true)
	if err != nil || reader.loads != 0 || !strings.Contains(string(mustJSON(page)), "second") {
		t.Fatal(reader.loads, page, err)
	}
}

// E1: a record added between the open and the first request is shown.
func TestLoadedRecordsIncludeLaterAppends(t *testing.T) {
	session, state, _ := loadedSession(t, loadedTurns...)
	reader := readerFor(session)
	appendRecords(t, session, said("user", "third"))
	if text := latestText(t, reader, state); !strings.Contains(text, "third") || reader.loads != 0 {
		t.Fatal(reader.loads, text)
	}
	appendRecords(t, session, said("user", "fourth"))
	if text := latestText(t, reader, state); !strings.Contains(text, "fourth") || reader.loads != 0 {
		t.Fatal(reader.loads, text)
	}
}

// E2: another session and a replaced file give no old page.
func TestLoadedRecordsLeaveAReplacedJournal(t *testing.T) {
	session, state, path := loadedSession(t, loadedTurns...)
	reader := readerFor(session)
	other, otherPath := newTestSession(t, state, "Loaded02", "/work")
	defer testutil.Close(t, other)
	appendRecords(t, other, said("user", "elsewhere"))
	page, err := reader.Read(state, "Loaded02", nil, 0, 0, true)
	if err != nil || reader.loads != 1 || !strings.Contains(string(mustJSON(page)), "elsewhere") {
		t.Fatal(reader.loads, page, err)
	}
	// Another writer replaces the journal file, as a rollover does.
	data, err := os.ReadFile(otherPath)
	if err != nil {
		t.Fatal(err)
	}
	replacement := path + ".new"
	if err := os.WriteFile(replacement, data, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(replacement, path); err != nil {
		t.Fatal(err)
	}
	if text := latestText(t, reader, state); !strings.Contains(text, "elsewhere") || reader.loads != 2 {
		t.Fatal(reader.loads, text)
	}
}

// E2: after a rollover the reader loads the new file.
func TestLoadedRecordsStopAfterARollover(t *testing.T) {
	session, state, _ := loadedSession(t, loadedTurns...)
	large := `{"type":"reasoning","text":"` + strings.Repeat("a", 1<<20) + `"}`
	for range journalLimit>>20 + 2 {
		appendRecords(t, session, large)
	}
	appendRecords(t, session, said("user", "after rollover"))
	reader := readerFor(session)
	if text := latestText(t, reader, state); !strings.Contains(text, "after rollover") || reader.loads != 1 {
		t.Fatal(reader.loads, text)
	}
}

// E3: a second handle and a second process write to the journal.
func TestLoadedRecordsSeeOtherWriters(t *testing.T) {
	session, state, path := loadedSession(t, loadedTurns...)
	reader := readerFor(session)
	if err := session.Handle().Append(jsontext.Value(said("user", "from a handle"))); err != nil {
		t.Fatal(err)
	}
	if text := latestText(t, reader, state); !strings.Contains(text, "from a handle") || reader.loads != 0 {
		t.Fatal(reader.loads, text)
	}
	// The handle record is not merged yet, so the next identity is one higher.
	session.SyncExternal()
	line, err := encodeJournalLine(session.RecordCount()+1, jsontext.Value(said("user", "from a process")))
	if err != nil {
		t.Fatal(err)
	}
	appendBytes(t, path, line)
	if text := latestText(t, reader, state); !strings.Contains(text, "from a process") || reader.loads != 1 {
		t.Fatal(reader.loads, text)
	}
	// A later append of the owner does not make the foreign record covered.
	if _, ok := session.loadedRecords(path); ok {
		t.Fatal("covers a foreign record")
	}
}

// E4: a large journal with a record index keeps no record list.
func TestLoadedRecordsAreReleasedWithAnIndex(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Loaded04")
	session := openStubbed(t, path)
	reader := readerFor(session)
	if _, err := reader.Read(state, "Loaded04", nil, 0, 0, true); err != nil {
		t.Fatal(err)
	}
	if reader.loads != 0 || reader.kept.records != nil || reader.kept.archive != nil || reader.kept.disk == nil {
		t.Fatal(reader.loads, len(reader.kept.records), reader.kept.disk != nil)
	}
	var disk HistoryReader
	if _, err := disk.Read(state, "Loaded04", nil, 0, 0, true); err != nil || !reflect.DeepEqual(reader.kept.pages, disk.kept.pages) {
		t.Fatal("pages differ", err)
	}
}

// E4: without a record index the reader must not keep the session file, which
// the session can close.
func TestBorrowedArchiveIsNotCached(t *testing.T) {
	session, state, _ := loadedSession(t, loadedTurns...)
	// One record more than the file holds, so no record index can be built.
	records := append(slices.Clone(session.Records()), jsontext.Value(said("user", "unwritten")))
	reader := &HistoryReader{Loaded: func(string) (LoadedJournal, bool) {
		return LoadedJournal{Records: records, Archive: &ArchiveReader{}}, true
	}}
	latestText(t, reader, state)
	if reader.kept.archive == nil || reader.kept.key != (journalKey{}) {
		t.Fatal("cached a borrowed archive", reader.kept.key)
	}
}

// E5: older pages and favorite pages match the disk reader.
func TestLoadedRecordsGiveTheSamePages(t *testing.T) {
	session, state, _ := loadedSession(t, append(append([]string{}, loadedTurns...),
		`{"type":"page_favorite","prompt_id":2,"favorite":true}`)...)
	reader := readerFor(session)
	sameReplies(t, reader, state)
	if reader.loads != 0 {
		t.Fatal(reader.loads)
	}
}

// E6: a corrupt journal gives the same error as before.
func TestLoadedRecordsKeepTheCorruptJournalError(t *testing.T) {
	session, state, path := loadedSession(t, loadedTurns...)
	appendBytes(t, path, []byte("{\"broken\"\n{}\n"))
	reader := readerFor(session)
	var disk HistoryReader
	_, got := reader.Read(state, "Loaded01", nil, 0, 0, true)
	_, want := disk.Read(state, "Loaded01", nil, 0, 0, true)
	if want == nil || errorText(got) != errorText(want) || reader.loads != 1 {
		t.Fatal(reader.loads, got, want)
	}
}

// The permission check of a disk read stays.
func TestLoadedRecordsKeepThePermissionCheck(t *testing.T) {
	session, state, path := loadedSession(t, loadedTurns...)
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	reader := readerFor(session)
	if _, err := reader.Read(state, "Loaded01", nil, 0, 0, true); err == nil ||
		!strings.Contains(err.Error(), "owner-only") || reader.loads != 1 {
		t.Fatal(reader.loads, err)
	}
}

// E7: a session without an interaction keeps its error.
func TestLoadedRecordsWithoutAnInteraction(t *testing.T) {
	session, state, _ := loadedSession(t)
	reader := readerFor(session)
	if _, err := reader.Read(state, "Loaded01", nil, 0, 0, true); errorText(err) != "no interactions yet" || reader.loads != 0 {
		t.Fatal(reader.loads, err)
	}
}

// History reads run while records are appended. Run with -race.
func TestLoadedRecordsWhileAppending(t *testing.T) {
	session, state, _ := loadedSession(t, loadedTurns...)
	reader := readerFor(session)
	var writer sync.WaitGroup
	writer.Go(func() {
		for n := range 50 {
			if err := session.Append(jsontext.Value(said("user", strconv.Itoa(n)))); err != nil {
				t.Error(err)
			}
		}
	})
	for range 20 {
		latestText(t, reader, state)
	}
	writer.Wait()
	sameReplies(t, reader, state)
}

// A busy writer does not block a history read.
func TestLoadedRecordsDoNotWaitForTheWriter(t *testing.T) {
	session, state, path := loadedSession(t, loadedTurns...)
	session.shared.mu.Lock()
	reader := readerFor(session)
	text := latestText(t, reader, state)
	session.shared.mu.Unlock()
	if !strings.Contains(text, "second") || reader.loads != 1 {
		t.Fatal(reader.loads, text)
	}
	testutil.Close(t, session)
	if _, ok := session.loadedRecords(path); ok {
		t.Fatal("closed session hands over records")
	}
}

func errorText(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}
