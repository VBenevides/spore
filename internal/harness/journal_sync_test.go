package harness

import (
	"encoding/json/jsontext"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func syncRecord(n int) jsontext.Value {
	return jsontext.Value(`{"type":"tool_intent","id":"` + strconv.Itoa(n) + `","name":"bash"}`)
}

func newSyncSession(t *testing.T) (*Session, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "s.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = session.Close() })
	return session, path
}

func appendSync(t *testing.T, session *Session, n int) {
	t.Helper()
	if err := session.Append(syncRecord(n)); err != nil {
		t.Fatal(err)
	}
}

// E1: a killed process keeps each appended record, also without a sync.
func TestKilledProcessKeepsDeferredRecords(t *testing.T) {
	if path := os.Getenv("SPORE_SYNC_KILL"); path != "" {
		session, err := CreateNewSession(path)
		if err != nil {
			t.Fatal(err)
		}
		session.DeferSync()
		appendSync(t, session, 1)
		if err := session.Sync(); err != nil {
			t.Fatal(err)
		}
		appendSync(t, session, 2)
		_ = syscall.Kill(os.Getpid(), syscall.SIGKILL)
		select {}
	}
	path := filepath.Join(t.TempDir(), "s.jsonl")
	child := exec.Command(os.Args[0], "-test.run=^TestKilledProcessKeepsDeferredRecords$")
	child.Env = append(os.Environ(), "SPORE_SYNC_KILL="+path)
	if output, err := child.CombinedOutput(); err == nil || !strings.Contains(err.Error(), "killed") {
		t.Fatal(err, string(output))
	}
	session, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, session)
	if session.RecordCount() != 2 {
		t.Fatal(session.RecordCount())
	}
}

// E1: a power loss can damage only the records after the last sync. The open
// removes that tail and keeps the durable records.
func TestPowerLossTailIsRepaired(t *testing.T) {
	session, path := newSyncSession(t)
	session.DeferSync()
	appendSync(t, session, 1)
	if err := session.Sync(); err != nil {
		t.Fatal(err)
	}
	durable, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	appendSync(t, session, 2)
	appendSync(t, session, 3)
	all, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	// The data of record 2 was lost, but the data after it reached the disk.
	second := len(durable) + strings.IndexByte(string(all[len(durable):]), '\n')
	for i := len(durable); i < second; i++ {
		all[i] = 0
	}
	for name, damaged := range map[string][]byte{
		"zero record":  all,
		"zero tail":    append(append([]byte{}, durable...), make([]byte, 4096)...),
		"short record": all[:len(durable)+7],
	} {
		copied := filepath.Join(t.TempDir(), "s.jsonl")
		if err := os.WriteFile(copied, damaged, 0o600); err != nil {
			t.Fatal(err)
		}
		reopened, err := OpenSession(copied)
		if err != nil {
			t.Fatal(name, err)
		}
		if reopened.RecordCount() != 1 {
			t.Error(name, reopened.RecordCount())
		}
		_ = reopened.Close()
	}
	// Damage far before the end is not a torn tail.
	far := append(append([]byte{}, durable...), make([]byte, deferredLimit+1)...)
	far = append(far, '\n')
	copied := filepath.Join(t.TempDir(), "s.jsonl")
	if err := os.WriteFile(copied, far, 0o600); err != nil {
		t.Fatal(err)
	}
	if reopened, err := OpenSession(copied); err == nil {
		_ = reopened.Close()
		t.Fatal("accepted corruption")
	}
}

// E2: a failed sync poisons the writer until the session is opened again.
func TestFailedSyncPoisonsTheWriter(t *testing.T) {
	session, _ := newSyncSession(t)
	end := session.DeferSync()
	appendSync(t, session, 1)
	// A null device accepts a write and refuses a sync.
	null, err := os.OpenFile(os.DevNull, os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	file := session.shared.file
	session.shared.file = null
	defer testutil.Close(t, file)
	if err := session.Sync(); err == nil {
		t.Fatal("sync succeeded")
	}
	if err := session.Append(syncRecord(2)); err == nil {
		t.Fatal("appended to a poisoned session")
	}
	if err := end(); err == nil {
		t.Fatal("turn end succeeded")
	}
}

// E4: a rollover replaces the file while syncs wait.
func TestRolloverInADeferredScope(t *testing.T) {
	session, path := newSyncSession(t)
	end := session.DeferSync()
	large := jsontext.Value(`{"type":"reasoning","text":"` + strings.Repeat("a", 1<<20) + `"}`)
	for range journalLimit>>20 + 2 {
		if err := session.Append(large); err != nil {
			t.Fatal(err)
		}
	}
	appendSync(t, session, 1)
	if err := end(); err != nil {
		t.Fatal(err)
	}
	if session.shared.unsynced != 0 {
		t.Fatal(session.shared.unsynced)
	}
	count := session.RecordCount()
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reopened)
	if reopened.RecordCount() != count {
		t.Fatal(reopened.RecordCount(), count)
	}
}

// E5: the owner and a handle append to one journal.
func TestTwoWritersKeepOneChain(t *testing.T) {
	session, path := newSyncSession(t)
	end := session.DeferSync()
	handle := session.Handle()
	var writers sync.WaitGroup
	writers.Go(func() {
		for n := range 50 {
			if err := session.Append(syncRecord(n)); err != nil {
				t.Error(err)
			}
		}
	})
	writers.Go(func() {
		for n := range 50 {
			if err := handle.Append(syncRecord(100 + n)); err != nil {
				t.Error(err)
			}
		}
	})
	writers.Wait()
	if err := end(); err != nil {
		t.Fatal(err)
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenSession(path) // checks the ID and parent chain
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reopened)
	next := [2]int{0, 100}
	for _, record := range reopened.Records() {
		o, _ := parseObject(record)
		id, _ := objectString(o, "id")
		n, _ := strconv.Atoi(id)
		if n != next[n/100] {
			t.Fatal("order", n, next)
		}
		next[n/100]++
	}
	if next != [2]int{50, 150} {
		t.Fatal(next)
	}
}
