package harness

import (
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func newJournal(t *testing.T, path string, records ...string) *Session {
	t.Helper()
	session, err := CreateNewSession(path)
	must(t, err)
	for _, record := range records {
		must(t, session.Append(jsontext.Value(record)))
	}
	return session
}

func TestSessionStaleDescriptorAndFullDisk(t *testing.T) {
	path := filepath.Join(t.TempDir(), "session.jsonl")
	must(t, newJournal(t, path).Close())
	stale, err := os.OpenFile(path, os.O_RDWR, 0o600)
	must(t, err)
	defer testutil.Close(t, stale)
	maintenance, err := OpenIdleJournal(path)
	if err != nil || maintenance == nil {
		t.Fatal(maintenance, err)
	}
	if tryLock(stale) == nil {
		t.Fatal("maintenance holds no lock")
	}
	next, err := os.CreateTemp(filepath.Dir(path), "next")
	must(t, err)
	defer testutil.Close(t, next)
	must(t, tryLock(next))
	must(t, os.Rename(next.Name(), path))
	testutil.Close(t, maintenance.file)
	must(t, tryLock(stale))
	if verifyCanonicalJournal(path, stale) == nil {
		t.Fatal("a replaced descriptor became canonical")
	}
	current, err := os.OpenFile(path, os.O_RDWR, 0o600)
	must(t, err)
	defer testutil.Close(t, current)
	must(t, verifyCanonicalJournal(path, current))

	full, err := os.OpenFile("/dev/full", os.O_WRONLY, 0)
	if err != nil {
		t.Skip("no /dev/full")
	}
	defer testutil.Close(t, full)
	writer := journalWriter{file: full, nextID: 1}
	entry := jsontext.Value(`{"type":"session","workspace":"/work"}`)
	if err := writer.write(entry); err == nil || !strings.Contains(err.Error(), "os error 28") && !errors.Is(err, syscall.ENOSPC) {
		t.Fatal(err)
	}
	if err := writer.write(entry); err == nil || !strings.Contains(err.Error(), "previously failed") || writer.nextID != 1 {
		t.Fatal(err, writer.nextID)
	}
}

func TestSessionLiveReadDetachedAndHandles(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	must(t, EnsureLayout(state))
	path := filepath.Join(SessionsDir(state), "live.jsonl")
	session := newJournal(t, path,
		`{"type":"message","message":{"role":"user","text":"prompt"}}`,
		`{"type":"btw_message","prompt":"first","reply":"answer one"}`,
		`{"type":"btw_message","prompt":"malformed"}`,
		`{"type":"btw_message","prompt":"second","reply":"answer two"}`)
	read := func(want int) {
		t.Helper()
		records, err := ReadLiveRecords(state, "live")
		if err != nil || len(records) != want {
			t.Fatal(len(records), want, err)
		}
	}
	read(4)
	var got []string
	for _, message := range session.DetachedMessages() {
		got = append(got, string(mustJSON(message)))
	}
	var want []string
	for _, message := range []models.Message{models.UserMessage("first"), models.AssistantText("answer one"),
		models.UserMessage("second"), models.AssistantText("answer two")} {
		want = append(want, string(mustJSON(message)))
	}
	if strings.Join(got, "\n") != strings.Join(want, "\n") {
		t.Fatal(got)
	}

	handle := session.Handle()
	var group sync.WaitGroup
	for writer := range 4 {
		group.Go(func() {
			for n := range 25 {
				if err := handle.Append(jsontext.Value(`{"type":"note","w":` + strconv.Itoa(writer) + `,"n":` + strconv.Itoa(n) + `}`)); err != nil {
					t.Error(err)
				}
			}
		})
	}
	for n := range 25 {
		must(t, session.Append(jsontext.Value(`{"type":"note","owner":`+strconv.Itoa(n)+`}`)))
	}
	group.Wait()
	session.SyncExternal()
	read(4 + 125)
	records, err := ReadLiveRecords(state, "live")
	must(t, err)
	if len(session.Records()) != len(records) {
		t.Fatal(len(session.Records()), len(records))
	}
	for index, record := range records {
		if string(record) != string(session.Records()[index]) {
			t.Fatal(index, string(record))
		}
	}
	file, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
	must(t, err)
	_, err = file.WriteString(`{"version":1,`)
	must(t, err)
	must(t, file.Close())
	read(129)
	must(t, session.Close())
	if handle.Append(jsontext.Value(`{"type":"note"}`)) == nil {
		t.Fatal("a closed session accepted a write")
	}
}

func TestBranchFailedForkLeavesNoSession(t *testing.T) {
	state := t.TempDir()
	records := []jsontext.Value{jsontext.Value(`{"type":"session"}`)}
	for turn := range 20 {
		records = append(records, mustJSON(map[string]any{"type": "message", "message": models.UserMessage("question " + strconv.Itoa(turn))}))
		records = append(records, mustJSON(map[string]any{"type": "interaction_timing", "prompt_id": len(records), "status": "completed", "elapsed_ms": 1}))
	}
	sessions := func() int {
		found, err := filepath.Glob(filepath.Join(SessionsDir(state), "*.jsonl"))
		must(t, err)
		return len(found)
	}
	_, err := ForkRecords(state, "source", records, 20, nil)
	must(t, err)
	if sessions() != 1 {
		t.Fatal(sessions())
	}
	records[21] = mustJSON(map[string]any{"type": "message", "message": models.UserMessage(strings.Repeat("x", 3<<20))})
	if _, err := ForkRecords(state, "source", records, 20, nil); err == nil || !strings.Contains(err.Error(), "exceeds 2 MiB") || sessions() != 1 {
		t.Fatal(err, sessions())
	}
}

func TestTrashExpiryAndLiveJournal(t *testing.T) {
	root := t.TempDir()
	must(t, EnsurePrivateDir(SessionsDir(root)))
	var paths []string
	var live *Session
	for index, directory := range SessionDirectories(root) {
		paths = append(paths, filepath.Join(directory, "session1.jsonl"))
		journal := newJournal(t, paths[index], `{"type":"session","workspace":"/work"}`)
		if index == 0 {
			live = journal
		} else {
			must(t, journal.Close())
		}
	}
	images := []string{filepath.Join(SessionsDir(root), "session1", "images"), filepath.Join(root, "session1", "images")}
	for _, directory := range images {
		must(t, os.MkdirAll(directory, 0o700))
		must(t, os.WriteFile(filepath.Join(directory, "a.png"), []byte("image"), 0o600))
	}
	must(t, markTrash(root, "session1"))
	deleted, err := trashDeletedAt(root, "session1")
	must(t, err)
	expiry := deleted.Add(trashRetention)
	if !trashRestorable(root, "session1", expiry.Add(-time.Second)) || trashRestorable(root, "session1", expiry) {
		t.Fatal("wrong expiry")
	}
	var report Report
	purgeTrash(root, nil, expiry, &report)
	if report.SessionsDeleted != 0 || report.LiveSkipped != 1 {
		t.Fatal(report)
	}
	must(t, live.Close())
	report = Report{}
	purgeTrash(root, nil, expiry, &report)
	if report.SessionsDeleted != 1 || report.Errors != 0 || report.BytesFreed == 0 {
		t.Fatal(report)
	}
	for _, path := range append(append(paths, images...), filepath.Join(root, "session1")) {
		if _, err := os.Lstat(path); !errors.Is(err, os.ErrNotExist) {
			t.Error("kept", path)
		}
	}
}

func TestTrashRefusesUnsafeEntries(t *testing.T) {
	purge := func(root string) Report {
		t.Helper()
		var report Report
		purgeTrash(root, nil, time.Now().Add(trashRetention+time.Hour), &report)
		return report
	}
	header := `{"type":"session","workspace":"/work"}`

	root := t.TempDir()
	external := filepath.Join(root, "external")
	must(t, os.Mkdir(external, 0o700))
	must(t, os.WriteFile(filepath.Join(external, "keep.bin"), []byte("keep"), 0o600))
	must(t, os.Symlink(external, filepath.Join(root, "session1")))
	must(t, newJournal(t, filepath.Join(root, "session1.jsonl"), header).Close())
	must(t, markTrash(root, "session1"))
	report := purge(root)
	_, kept := os.Stat(filepath.Join(external, "keep.bin"))
	_, link := os.Lstat(filepath.Join(root, "session1"))
	if report.SessionsDeleted != 0 || report.Errors == 0 || kept != nil || link != nil {
		t.Fatal(report, kept, link)
	}

	root = t.TempDir()
	must(t, EnsurePrivateDir(SessionsDir(root)))
	must(t, newJournal(t, filepath.Join(SessionsDir(root), "session1.jsonl"), header).Close())
	must(t, os.Mkdir(filepath.Join(root, "session1"), 0o700))
	must(t, os.WriteFile(filepath.Join(root, "session1", "keep.txt"), []byte("unrelated"), 0o600))
	must(t, markTrash(root, "session1"))
	report = purge(root)
	data, err := os.ReadFile(filepath.Join(root, "session1", "keep.txt"))
	if report.SessionsDeleted != 0 || report.Errors == 0 || err != nil || string(data) != "unrelated" {
		t.Fatal(report, err)
	}

	root = t.TempDir()
	must(t, markTrash(root, "session1"))
	marker := trashPath(root, "session1")
	must(t, os.WriteFile(marker, []byte("invalid"), 0o600))
	if !trashContains(root, "session1") || trashRestorable(root, "session1", time.Now()) {
		t.Fatal("a damaged tombstone restored the session")
	}
	must(t, os.Remove(marker))
	external = filepath.Join(root, "external")
	must(t, os.WriteFile(external, []byte(`{"deleted_at":0}`), 0o600))
	must(t, os.Symlink(external, marker))
	report = purge(root)
	if _, err := os.Stat(external); err != nil || report.SessionsDeleted != 0 || !trashContains(root, "session1") {
		t.Fatal(report, err)
	}
}

func TestPromptSnapshotSkillNamesAndStablePrefix(t *testing.T) {
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.ADHD = filepath.Join(root, "workspace"), filepath.Join(root, "state"), false
	must(t, os.Mkdir(config.Workspace, 0o700))
	must(t, EnsurePrivateDir(config.StateDir))
	must(t, os.WriteFile(filepath.Join(config.Workspace, "before.rs"), []byte("before"), 0o600))
	project := ProjectSnapshot(config.Workspace)
	compose := func() string {
		t.Helper()
		system, err := SystemWithSnapshot(&config, project)
		must(t, err)
		return system
	}
	first := compose()
	must(t, os.Remove(filepath.Join(config.Workspace, "before.rs")))
	must(t, os.WriteFile(filepath.Join(config.Workspace, "after.rs"), []byte("after"), 0o600))
	snapshotCacheState.Lock()
	clear(snapshotCacheState.entries)
	snapshotCacheState.Unlock()
	if !strings.Contains(ProjectSnapshot(config.Workspace), "after.rs") || compose() != first ||
		!strings.Contains(first, "before.rs") || strings.Contains(first, "after.rs") {
		t.Fatal("the session snapshot changed")
	}
	config.ADHD = true
	if got := compose(); got != first+"\n\n"+ADHDRules {
		t.Fatal(got[min(len(got), len(first)):])
	}

	if formatSkillNames(nil) != "" || !strings.Contains(formatSkillNames([]string{`a<&"'>`}), "a&lt;&amp;&quot;&apos;&gt;") {
		t.Fatal("wrong skill names")
	}
	var many []string
	for n := range 34 {
		many = append(many, "skill-"+strconv.Itoa(100+n))
	}
	section := formatSkillNames(many)
	if strings.Count(section, "\n- ") != 32 || !strings.Contains(section, "2 names omitted.") || strings.Contains(section, "skill-132") {
		t.Fatal(section)
	}
	side := SideSystem(&config)
	if !strings.Contains(side, "no tools") || strings.Contains(side, "`bash`") || strings.Contains(side, "Use `read`") {
		t.Fatal(side)
	}
}
