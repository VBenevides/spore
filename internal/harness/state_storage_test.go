package harness

import (
	"context"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func ageFile(t *testing.T, path string, age time.Duration) {
	t.Helper()
	stamp := time.Now().Add(-age)
	if err := os.Chtimes(path, stamp, stamp); err != nil {
		t.Fatal(err)
	}
}

func TestStorageRemovesOldSessionsButKeepsLiveAndRecent(t *testing.T) {
	state := t.TempDir()
	old, oldPath := newTestSession(t, state, "oldsession", "/work")
	if err := old.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"hi","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, old)
	recent, recentPath := newTestSession(t, state, "recentsession", "/work")
	testutil.Close(t, recent)
	live, livePath := newTestSession(t, state, "livesession", "/work")
	defer testutil.Close(t, live)
	ageFile(t, oldPath, 9*24*time.Hour)
	images := filepath.Join(state, "sessions", "oldsession", "images")
	if err := os.MkdirAll(images, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(images, "a.png"), make([]byte, 64), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{
		filepath.Join(state, "sessions", "oldsession", "images", "a.png"),
		filepath.Join(state, "sessions", "oldsession"),
	} {
		ageFile(t, path, 9*24*time.Hour)
	}
	report := Clean(state, StoragePolicy{SessionHours: 7 * 24}, nil)
	if report.SessionsDeleted != 1 || report.BytesFreed == 0 {
		t.Fatalf("report = %+v", report)
	}
	if _, err := os.Stat(oldPath); !os.IsNotExist(err) {
		t.Fatalf("old journal still exists")
	}
	if _, err := os.Stat(recentPath); err != nil {
		t.Fatalf("recent journal was deleted: %v", err)
	}
	if _, err := os.Stat(livePath); err != nil {
		t.Fatalf("live journal was deleted: %v", err)
	}
	if _, err := os.Stat(filepath.Join(state, "sessions", "oldsession")); !os.IsNotExist(err) {
		t.Fatalf("old images remained")
	}
	if !strings.Contains(StorageSummary(&report), "Storage clean:") || !strings.Contains(StorageSummary(&report), "session(s)") {
		t.Fatalf("summary = %s", StorageSummary(&report))
	}
	if report2 := Clean(state, StoragePolicy{SessionHours: 7 * 24}, nil); report2.SessionsDeleted != 0 {
		t.Fatalf("second clean deleted again: %+v", report2)
	}
}

func TestProjectTmpCleanupDoesNotFollowLinks(t *testing.T) {
	workspace := t.TempDir()
	external := t.TempDir()
	keep := filepath.Join(external, "keep.txt")
	if err := os.WriteFile(keep, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	ageFile(t, keep, 48*time.Hour)
	tmp := filepath.Join(workspace, ".agent-work", "tmp")
	if err := os.MkdirAll(filepath.Join(tmp, "nested"), 0o700); err != nil {
		t.Fatal(err)
	}
	oldFile := filepath.Join(tmp, "old.txt")
	recentFile := filepath.Join(tmp, "recent.txt")
	nestedOld := filepath.Join(tmp, "nested", "old.bin")
	link := filepath.Join(tmp, "old-link")
	for _, path := range []string{oldFile, recentFile, nestedOld} {
		if err := os.WriteFile(path, []byte(strings.Repeat("a", 32)), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Symlink(keep, link); err != nil {
		t.Fatal(err)
	}
	ageFile(t, oldFile, 13*time.Hour)
	ageFile(t, nestedOld, 13*time.Hour)
	oldTime := unix.NsecToTimespec(time.Now().Add(-13 * time.Hour).UnixNano())
	if err := unix.UtimesNanoAt(unix.AT_FDCWD, link, []unix.Timespec{oldTime, oldTime}, unix.AT_SYMLINK_NOFOLLOW); err != nil {
		t.Fatal(err)
	}
	report := StorageReport{}
	CleanProjectTmp(workspace, &report)
	if report.ProjectTmpEntriesDeleted != 3 {
		t.Fatalf("deleted = %d, report=%+v", report.ProjectTmpEntriesDeleted, report)
	}
	if _, err := os.Stat(oldFile); !os.IsNotExist(err) {
		t.Fatal("old file remained")
	}
	if _, err := os.Stat(nestedOld); !os.IsNotExist(err) {
		t.Fatal("nested old file remained")
	}
	if _, err := os.Stat(recentFile); err != nil {
		t.Fatalf("recent file removed: %v", err)
	}
	if _, err := os.Stat(keep); err != nil {
		t.Fatalf("symlink target was removed: %v", err)
	}
	if _, err := os.Lstat(link); !os.IsNotExist(err) {
		t.Fatal("old symlink remained")
	}
	if _, err := os.Stat(tmp); err != nil {
		t.Fatalf("tmp directory removed: %v", err)
	}
}

func TestTrashDeleteRestoreAndExpiry(t *testing.T) {
	state := t.TempDir()
	config := DefaultConfig()
	config.StateDir = state
	config.Workspace = "/work"
	session, path := newTestSession(t, state, "trashsession", "/work")
	if err := session.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"hi","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	if err := DeleteIdleSession(&config, "trashsession"); err == nil {
		t.Fatal("deleting a live session succeeded")
	}
	testutil.Close(t, session)
	if err := DeleteIdleSession(&config, "trashsession"); err != nil {
		t.Fatal(err)
	}
	if !trashContains(state, "trashsession") {
		t.Fatal("tombstone missing")
	}
	if len(sessionCandidates(state)) != 0 {
		t.Fatal("trashed session is still listed")
	}
	if err := RestoreSession(&config, "trashsession"); err != nil {
		t.Fatal(err)
	}
	if len(sessionCandidates(state)) != 1 {
		t.Fatal("restored session is not listed")
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	// An old tombstone purges owned files but not a live journal.
	session2, _ := newTestSession(t, state, "oldtrash", "/work")
	testutil.Close(t, session2)
	if err := markTrash(state, "oldtrash"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(trashPath(state, "oldtrash"), []byte(`{"deleted_at":1}`), 0o600); err != nil {
		t.Fatal(err)
	}
	report := StorageReport{}
	purgeTrash(state, nil, time.Now(), &report)
	if report.SessionsDeleted != 1 {
		t.Fatalf("purged = %+v", report)
	}
	if trashContains(state, "oldtrash") {
		t.Fatal("expired tombstone remained")
	}
	if _, err := os.Stat(filepath.Join(state, "sessions", "oldtrash.jsonl")); !os.IsNotExist(err) {
		t.Fatal("expired journal remained")
	}
}

func TestTrashRefusesSymlinkedLegacyImages(t *testing.T) {
	state := t.TempDir()
	session, _ := newTestSession(t, state, "legacy1", "/work")
	testutil.Close(t, session)
	if err := markTrash(state, "legacy1"); err != nil {
		t.Fatal(err)
	}
	external := t.TempDir()
	keep := filepath.Join(external, "keep.txt")
	if err := os.WriteFile(keep, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(external, filepath.Join(state, "legacy1")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(trashPath(state, "legacy1"), []byte(`{"deleted_at":1}`), 0o600); err != nil {
		t.Fatal(err)
	}
	report := StorageReport{}
	purgeTrash(state, nil, time.Now(), &report)
	if report.SessionsDeleted != 0 || report.Errors == 0 {
		t.Fatalf("report = %+v", report)
	}
	if _, err := os.Stat(keep); err != nil {
		t.Fatalf("symlink target removed: %v", err)
	}
}

func TestPeriodicCleanupStopsAndReports(t *testing.T) {
	state := t.TempDir()
	workspace := t.TempDir()
	reports := make(chan StorageReport, 4)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan struct{})
	go func() {
		RunPeriodicCleanup(ctx, state, workspace, StoragePolicy{}, func() string { return "" }, 10*time.Millisecond, nil, func(report *StorageReport) {
			reports <- *report
		})
		close(done)
	}()
	tmp := filepath.Join(workspace, ".agent-work", "tmp")
	if err := os.MkdirAll(tmp, 0o700); err != nil {
		t.Fatal(err)
	}
	oldFile := filepath.Join(tmp, "old.txt")
	if err := os.WriteFile(oldFile, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	ageFile(t, oldFile, 13*time.Hour)
	select {
	case report := <-reports:
		if report.ProjectTmpEntriesDeleted != 1 {
			t.Fatalf("report = %+v", report)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("periodic cleanup did not report")
	}
	cancel()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		t.Fatal("periodic cleanup did not stop")
	}
}

func TestUsageHistoryRetentionAndMalformedFile(t *testing.T) {
	state := t.TempDir()
	history := NewUsageHistory(state)
	account := "acct"
	if err := history.Record(1_000_000, "openai", &account, 1, 2); err != nil {
		t.Fatal(err)
	}
	if err := history.Record(1_000_000+usageRetentionSecs+1, "openai", &account, 3, 4); err != nil {
		t.Fatal(err)
	}
	summary := history.Summary("openai", &account, 1_000_000+usageRetentionSecs+10)
	if summary.SevenDays.InputTokens != 3 {
		t.Fatalf("summary = %+v", summary)
	}
	if err := os.WriteFile(filepath.Join(state, usageFileName), []byte("not json"), 0o600); err != nil {
		t.Fatal(err)
	}
	empty := history.Summary("openai", &account, 1_000_000+usageRetentionSecs+20)
	if empty != (protocol.LocalUsage{}) {
		t.Fatalf("malformed history surfaced data: %+v", empty)
	}
}

func TestBranchLabelAndTree(t *testing.T) {
	label := "  main  "
	clean, err := branchLabelText(&label)
	if err != nil || clean == nil || *clean != "main" {
		t.Fatalf("label = %v, %v", clean, err)
	}
	bad := "main/other"
	if _, err := branchLabelText(&bad); err == nil {
		t.Fatal("slash label accepted")
	}
}
