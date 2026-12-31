package harness

import (
	"bufio"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"

	"encoding/json/jsontext"
)

// writeTailMemoryJournal writes directly to disk so the fixture does not remain
// as a second complete journal in the measured heap.
func writeTailMemoryJournal(t *testing.T, path string, archived, active, filler int) {
	t.Helper()
	file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	must(t, err)
	writer := bufio.NewWriter(file)
	id := 0
	appendEntry := func(entry string) {
		t.Helper()
		id++
		line, err := encodeJournalLine(id, jsontext.Value(entry))
		must(t, err)
		_, err = writer.Write(line)
		must(t, err)
	}
	text := strings.Repeat("x", filler)
	for index := 0; index < archived/3; index++ {
		appendEntry(said("user", fmt.Sprintf("ask %d %s", index, text)))
		appendEntry(fmt.Sprintf(`{"type":"message","message":{"role":"assistant","text":%q,"tool_calls":[{"id":%q,"name":"read","arguments":"{}"}]}}`, fmt.Sprintf("turn %d %s", index, text), fmt.Sprintf("call-%d", index)))
		appendEntry(fmt.Sprintf(`{"type":"tool_outcome","id":%q,"message":{"role":"tool","tool_call_id":%q,"text":%q}}`, fmt.Sprintf("call-%d", index), fmt.Sprintf("call-%d", index), fmt.Sprintf("out %d %s", index, text)))
	}
	appendEntry(fmt.Sprintf(`{"type":"context_checkpoint","through":%d,"active_from":%d,"summary":%q}`, archived-5, archived-2, "archived summary "+text))
	for index := range active {
		role := "user"
		if index%2 != 0 {
			role = "assistant"
		}
		appendEntry(said(role, fmt.Sprintf("live %d %s", index, text)))
	}
	must(t, writer.Flush())
	must(t, file.Close())
}

func copyTailMemoryJournal(t *testing.T, path string) string {
	t.Helper()
	copyPath := filepath.Join(t.TempDir(), filepath.Base(path))
	data, err := os.ReadFile(path)
	must(t, err)
	must(t, os.WriteFile(copyPath, data, 0o600))
	return copyPath
}

func retainedTailLoad(t *testing.T, path string, active bool) (*Session, uint64) {
	t.Helper()
	runtime.GC()
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	var session *Session
	var err error
	if active {
		session, err = OpenSessionActive(path)
	} else {
		session, err = OpenSession(path)
	}
	must(t, err)
	runtime.GC()
	runtime.ReadMemStats(&after)
	runtime.KeepAlive(session)
	retained := uint64(0)
	if after.HeapAlloc > before.HeapAlloc {
		retained = after.HeapAlloc - before.HeapAlloc
	}
	return session, retained
}

func TestResumedJournalLiteLoadRetainsLessThanFullParse(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Tail0001.jsonl")
	writeTailMemoryJournal(t, path, 12000, 200, 1024)
	info, err := os.Stat(path)
	must(t, err)
	if info.Size() <= 8*1024*1024 {
		t.Fatal("fixture too small", info.Size())
	}
	copyPath := copyTailMemoryJournal(t, path)
	full, fullBytes := retainedTailLoad(t, copyPath, false)
	must(t, full.Close())
	full = nil
	lite, liteBytes := retainedTailLoad(t, path, true)
	defer checkTestClose(t, lite)
	if lite.Archive() == nil || len(lite.Records()) != 12201 {
		t.Fatal("lite load not active", len(lite.Records()))
	}
	t.Logf("full retained=%d lite retained=%d", fullBytes, liteBytes)
	if liteBytes >= fullBytes {
		t.Fatal("lite load did not reduce retained memory", liteBytes, fullBytes)
	}
}

func TestActiveTailPageIndexMatchesFullScan(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Tail0002.jsonl")
	writeTailMemoryJournal(t, path, 9000, 40, 128)
	full, err := OpenSession(copyTailMemoryJournal(t, path))
	must(t, err)
	defer checkTestClose(t, full)
	lite, err := OpenSessionActive(path)
	must(t, err)
	defer checkTestClose(t, lite)
	if lite.Archive() == nil || len(lite.Records()) != len(full.Records()) {
		t.Fatal("lite load not active")
	}
	if !reflect.DeepEqual(IndexPages(lite.Records()), IndexPages(full.Records())) {
		t.Fatal("page indexes differ")
	}
}

func TestActiveTailRestoreMatchesFullLoad(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Tail0003.jsonl")
	writeTailMemoryJournal(t, path, 6000, 30, 192)
	full, err := OpenSession(copyTailMemoryJournal(t, path))
	must(t, err)
	defer checkTestClose(t, full)
	lite, err := OpenSessionActive(path)
	must(t, err)
	defer checkTestClose(t, lite)
	if lite.Archive() == nil {
		t.Fatal("lite load not active")
	}
	want, err := Restore(full.Records())
	must(t, err)
	got, err := Restore(lite.Records())
	must(t, err)
	if !reflect.DeepEqual(got, want) {
		t.Fatal("restored history differs")
	}
}

func TestActiveTailWithoutCheckpointKeepsEveryRecord(t *testing.T) {
	session, path := idleSession(t)
	for index := range 3 {
		appendRecords(t, session, said("user", fmt.Sprintf("prompt %d %s", index, strings.Repeat("x", 2048))))
	}
	before, err := session.FullRecords()
	must(t, err)
	must(t, session.Close())
	lite, err := OpenSessionActive(path)
	must(t, err)
	defer checkTestClose(t, lite)
	if lite.Archive() != nil || len(lite.Records()) != 3 || !reflect.DeepEqual(lite.Records(), before) {
		t.Fatal("journal without checkpoint changed")
	}
	for _, record := range lite.Records() {
		if recordIsStub(record) {
			t.Fatal("record replaced with metadata")
		}
	}
}

func TestFortyMBJournalIndexRetainsLessThanTenMB(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Compact1.jsonl")
	file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	must(t, err)
	writer := bufio.NewWriter(file)
	id := 0
	appendEntry := func(entry string) {
		t.Helper()
		id++
		line, err := encodeJournalLine(id, jsontext.Value(entry))
		must(t, err)
		_, err = writer.Write(line)
		must(t, err)
	}
	text := strings.Repeat("x", 1024)
	for index := range 18000 {
		appendEntry(said("user", fmt.Sprintf("prompt %d %s", index, text)))
		appendEntry(said("assistant", fmt.Sprintf("reply %d %s", index, text)))
	}
	appendEntry(`{"type":"context_checkpoint","through":35997,"active_from":35999,"summary":"archived summary"}`)
	for index := range 100 {
		role := "user"
		if index%2 != 0 {
			role = "assistant"
		}
		appendEntry(said(role, fmt.Sprintf("active %d %s", index, text)))
	}
	must(t, writer.Flush())
	must(t, file.Close())
	info, err := os.Stat(path)
	must(t, err)
	if info.Size() < 40000000 || info.Size() >= 64*1024*1024 {
		t.Fatal("fixture size", info.Size())
	}
	var session *Session
	var loadErr error
	measurement := measureHeap(func() { session, loadErr = OpenSessionActive(path) })
	must(t, loadErr)
	defer checkTestClose(t, session)
	if session.Archive() == nil || len(session.Records()) != 36101 {
		t.Fatal("compact index not active")
	}
	retained := uint64(0)
	if measurement.retained > measurement.baseline {
		retained = measurement.retained - measurement.baseline
	}
	peak := referenceGrowth(measurement)
	runtime.KeepAlive(session)
	t.Logf("journal=%d retained=%d sampled peak=%d", info.Size(), retained, peak)
	if retained >= 10000000 {
		t.Fatal("retained index exceeds ten MB", retained)
	}
	if peak >= retained*2+2*1024*1024 || peak >= uint64(info.Size()) {
		t.Fatal("load peak exceeds retained-index bound", peak, retained)
	}
}
