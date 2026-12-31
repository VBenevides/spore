package harness

import (
	"bytes"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func largeJournal(t *testing.T, state, id string) string {
	t.Helper()
	path := cleanupJournal(t, state, id, 40, 40_000)
	if info, err := os.Stat(path); err != nil || info.Size() <= minJournalBytes {
		t.Fatal("journal is too small", err)
	}
	return path
}

func openStubbed(t *testing.T, path string) *Session {
	t.Helper()
	session, err := OpenSessionActive(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, session) })
	if session.Archive() == nil || session.Archive().Archived() == 0 {
		t.Fatal("no stubbed load")
	}
	return session
}

func openFull(t *testing.T, path string) *Session {
	t.Helper()
	session, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, session) })
	return session
}

func TestStubbedLoadKeepsTheOriginalsAndTheContext(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Answer01")
	lite := openStubbed(t, path)
	archive := lite.Archive()
	archived := archive.Archived()
	if !slices.ContainsFunc(lite.Records()[:archived], recordIsStub) || slices.ContainsFunc(lite.Records()[archived:], recordIsStub) {
		t.Fatal("stubs are in the wrong range")
	}
	if err := lite.RequireCompleteCalls(); err != nil {
		t.Fatal(err)
	}
	history, err := lite.History()
	if err != nil {
		t.Fatal(err)
	}
	originals, err := archive.Read(0, archived)
	if err != nil {
		t.Fatal(err)
	}
	restored, err := lite.FullRecords()
	if err != nil {
		t.Fatal(err)
	}
	count := lite.RecordCount()
	// The reader keeps the file open, so a rename does not break it.
	if err := os.Rename(path, path+".moved"); err != nil {
		t.Fatal(err)
	}
	if again, err := archive.Read(0, 3); err != nil || !reflect.DeepEqual(again, originals[:3]) {
		t.Fatal("read after rename", err)
	}
	for _, span := range [][2]int{{0, archived + 1}, {5, 2}, {-1, 1}} {
		if _, err := archive.Read(span[0], span[1]); err == nil {
			t.Fatal("accepted range", span)
		}
	}
	if empty, err := archive.Read(3, 3); err != nil || len(empty) != 0 {
		t.Fatal(empty, err)
	}
	if err := os.Rename(path+".moved", path); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, lite)

	full := openFull(t, path)
	want, err := full.History()
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(history, want) || count != full.RecordCount() {
		t.Fatal("the stubbed load changed the context")
	}
	if !reflect.DeepEqual(originals, full.Records()[:archived]) || !reflect.DeepEqual(restored, full.Records()) {
		t.Fatal("the originals differ")
	}
}

func TestStubbedLoadAppendsAndRepairs(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Chain001")
	size := func() int64 {
		info, err := os.Stat(path)
		if err != nil {
			t.Fatal(err)
		}
		return info.Size()
	}
	complete := size()
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_APPEND, 0)
	if err != nil {
		t.Fatal(err)
	}
	testutil.Write(t, file, `{"version":1,"id":`)
	testutil.Close(t, file)
	lite := openStubbed(t, path)
	if size() != complete {
		t.Fatal("the torn append remains")
	}
	// A stub must never reach the file.
	before := lite.RecordCount()
	stub := lite.Records()[slices.IndexFunc(lite.Records(), recordIsStub)]
	if lite.Append(stub) == nil || size() != complete {
		t.Fatal("wrote a stub")
	}
	if err := lite.Append(mustJSON(map[string]any{"type": "message", "message": models.UserMessage("after the load")})); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, lite)
	full := openFull(t, path)
	if full.RecordCount() != before+1 {
		t.Fatal(full.RecordCount(), before)
	}
}

func TestStubbedLoadRejectsDamage(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Bad00001")
	lines := bytes.Split(readFile(t, path), []byte("\n"))
	if !bytes.Contains(lines[100], []byte(`"parent":`)) {
		t.Fatal("no parent link")
	}
	lines[100] = []byte(strings.Replace(string(lines[100]), `"parent":`, `"parent":9`, 1))
	if err := os.WriteFile(path, bytes.Join(lines, []byte("\n")), 0o600); err != nil {
		t.Fatal(err)
	}
	if session, err := OpenSessionActive(path); err == nil {
		testutil.Close(t, session)
		t.Fatal("opened a broken chain")
	}
}
