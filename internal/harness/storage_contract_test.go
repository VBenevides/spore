package harness

import (
	"context"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

const storageHello = `{"type":"message","message":{"role":"user","text":"hi","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`

func storedSession(t *testing.T, state, id string, records ...string) string {
	t.Helper()
	session, path := newTestSession(t, state, id, "/work")
	for _, record := range append([]string{storageHello}, records...) {
		if err := session.Append(jsontext.Value(record)); err != nil {
			t.Fatal(err)
		}
	}
	testutil.Close(t, session)
	return path
}

func file(t *testing.T, path, content string, age time.Duration) string {
	t.Helper()
	must(t, os.MkdirAll(filepath.Dir(path), 0o700))
	must(t, os.WriteFile(path, []byte(content), 0o600))
	ageFile(t, path, age)
	return path
}

func gone(path string) bool {
	_, err := os.Lstat(path)
	return os.IsNotExist(err)
}

// outputDir makes a sandbox output directory with one file in it.
func outputDir(t *testing.T, state, session, tag string, age time.Duration) string {
	t.Helper()
	path := filepath.Join(ShellDir(state), session, "spore-sandbox-output-"+tag)
	file(t, filepath.Join(path, "big"), strings.Repeat("x", 4096), age)
	ageFile(t, path, age)
	return path
}

func deadOwner(t *testing.T, path string) {
	t.Helper()
	must(t, os.WriteFile(filepath.Join(path, sandbox.ScratchOwnerMarker), []byte(`{"pid":4294967294,"start":1}`), 0o600))
}

func sweep(state string, keep *string) (report StorageReport) {
	deleteAbandonedScratch(state, keep, time.Now(), time.Duration(AbandonedScratchHours)*time.Hour, &report)
	return report
}

func TestStorageSessionsAndTheirFiles(t *testing.T) {
	state := t.TempDir()
	const month = 30 * 24 * time.Hour
	favorite := storedSession(t, state, "Fav11111", `{"type":"page_favorite","prompt_id":1,"favorite":true}`)
	image := file(t, filepath.Join(state, "sessions", "Fav11111", "keep.png"), "image", 0)
	owned := filepath.Join(ShellDir(state), "Fav11111")
	file(t, filepath.Join(owned, "spore-sandbox-output-abc", "out"), "output", 0)
	idle := storedSession(t, state, "Zero1111")
	ageFile(t, favorite, month)
	ageFile(t, idle, 12*month)
	if report := Clean(state, StoragePolicy{}, nil); report.SessionsDeleted != 0 || gone(idle) || gone(favorite) {
		t.Fatal("a zero policy removed a session", report)
	}
	ageFile(t, favorite, month)
	report := Clean(state, StoragePolicy{SessionHours: 168}, ptr("Zero1111"))
	if report.SessionsDeleted != 1 || !gone(favorite) || !gone(image) || !gone(owned) || gone(idle) || report.BytesFreed < 6 {
		t.Error(report)
	}
	policy := PolicyFromConfig(ptr(DefaultConfig()))
	if policy.SessionHours != 168 || policy.ArchivedToolBytes != 32*1024 {
		t.Error(policy)
	}
}

func TestStorageShellScratch(t *testing.T) {
	state := t.TempDir()
	const month = 30 * 24 * time.Hour
	live, path := newTestSession(t, state, "Live2222", "/work")
	defer testutil.Close(t, live)
	ageFile(t, path, month)
	shell := ShellDir(state)
	kept, orphan, scratch := filepath.Join(shell, "Live2222"), filepath.Join(shell, "Orphan22"), filepath.Join(shell, "spore-output-abc")
	cache := file(t, filepath.Join(shell, ".cargo", "registry"), "cache", month)
	file(t, filepath.Join(scratch, "log"), "log", month)
	for _, directory := range []string{kept, orphan} {
		must(t, os.MkdirAll(directory, 0o700))
		ageFile(t, directory, month)
	}
	ageFile(t, scratch, month)
	report := Clean(state, StoragePolicy{SessionHours: 168}, ptr("Live2222"))
	if report.SessionsDeleted != 0 || report.ShellEntriesDeleted != 2 || gone(kept) || !gone(orphan) || !gone(scratch) || gone(cache) {
		t.Error(report)
	}
}

func TestStorageArchivedToolsAndStamps(t *testing.T) {
	state := t.TempDir()
	path := cleanupJournal(t, state, "Prune111", 2, 64<<10)
	policy := StoragePolicy{ArchivedToolBytes: 4096}
	if report := Clean(state, policy, nil); report.ToolsPruned != 2 {
		t.Fatal(report)
	}
	texts := toolTexts(t, state, "Prune111")
	if len(texts) != 3 || len(texts[0]) >= 64<<10 || !strings.Contains(texts[0], "archived tool output pruned") ||
		len(texts[1]) >= 64<<10 || len(texts[2]) != 64<<10 {
		t.Error(len(texts))
	}
	// An unchanged session is not opened again. Cleanup drops the stamp of a
	// session that it opens and finds locked.
	stamped := func() bool { _, ok := loadCleanupStamps(state).Sessions["Prune111"]; return ok }
	lock, err := OpenIdleJournal(path)
	must(t, err)
	defer testutil.Close(t, lock.file)
	Clean(state, policy, nil)
	if !stamped() {
		t.Error("an unchanged session was opened")
	}
	ageFile(t, path, time.Hour)
	Clean(state, policy, nil)
	if stamped() {
		t.Error("a changed session was not opened")
	}
}

func TestAbandonedScratchOwners(t *testing.T) {
	state := t.TempDir()
	const month = 30 * 24 * time.Hour
	dead := outputDir(t, state, "Other111", "dead", 0)
	deadOwner(t, dead)
	live := outputDir(t, state, "Other111", "live", month)
	must(t, sandbox.ClaimScratch(live))
	young := outputDir(t, state, "Other111", "young", 11*time.Hour)
	old := outputDir(t, state, "Other111", "old", 13*time.Hour)
	mine := outputDir(t, state, "Mine1111", "mine", month)
	for range 2 {
		report := sweep(state, ptr("Mine1111"))
		if report.Errors != 0 || report.LiveScratchBytes < 8192 || report.ScratchAbandoned > 2 {
			t.Error(report)
		}
	}
	if !gone(dead) || !gone(old) || gone(live) || gone(young) || gone(mine) {
		t.Error("wrong directories")
	}
	for _, name := range []string{"not-spore-output", "toolchains"} {
		other := file(t, filepath.Join(ShellDir(state), "Other111", name, "f"), "x", 3*month)
		ageFile(t, filepath.Dir(other), 3*month)
		if report := sweep(state, nil); gone(other) {
			t.Error(name, report)
		}
	}
}

func TestAbandonedScratchTrees(t *testing.T) {
	state := t.TempDir()
	outside := t.TempDir()
	keep := file(t, filepath.Join(outside, "keep.txt"), "keep", 0)
	readOnly := outputDir(t, state, "Other111", "ro", 0)
	deadOwner(t, readOnly)
	file(t, filepath.Join(readOnly, "cache", "sub", "f"), "x", 0)
	must(t, os.Symlink(outside, filepath.Join(readOnly, "link")))
	must(t, os.Chmod(filepath.Join(readOnly, "cache", "sub"), 0o555))
	must(t, os.Chmod(filepath.Join(readOnly, "cache"), 0o555))
	stray := filepath.Join(ShellDir(state), "Other111", "spore-sandbox-output-link")
	must(t, os.Symlink(outside, stray))
	if report := sweep(state, nil); report.Errors != 0 || !gone(readOnly) || !gone(stray) || gone(keep) {
		t.Error(report)
	}
	// A failed removal is counted and does not stop the pass.
	good := outputDir(t, state, "Other111", "good", 0)
	deadOwner(t, good)
	blocked := outputDir(t, state, "Block111", "blocked", 0)
	deadOwner(t, blocked)
	must(t, os.Chmod(filepath.Dir(blocked), 0o555))
	defer func() { testutil.Check(t, os.Chmod(filepath.Dir(blocked), 0o755)) }()
	report := sweep(state, nil)
	if !gone(good) || (os.Getuid() != 0 && (report.Errors != 1 || gone(blocked))) {
		t.Error(report)
	}
}

func TestAbandonedSessionTmp(t *testing.T) {
	state, host := t.TempDir(), t.TempDir()
	const month = 30 * 24 * time.Hour
	base := filepath.Join(host, "spore")
	tmp := func(base, id string, age time.Duration) string {
		path := filepath.Join(base, sandbox.PrivateTmpPrefix+id)
		file(t, filepath.Join(path, "obj.o"), strings.Repeat("x", 4096), age)
		ageFile(t, path, age)
		return path
	}
	sweepTmp := func(keep *string) (report StorageReport) {
		deleteAbandonedSessionTmp(state, host, keep, time.Now(), 12*time.Hour, &report)
		return report
	}
	onDisk, inState := tmp(base, "Dead1111", 0), tmp(filepath.Join(ShellDir(state), "tmp"), "Dead2222", 0)
	deadOwner(t, onDisk)
	deadOwner(t, inState)
	file(t, filepath.Join(onDisk, "pkg", "mod", "f.go"), "x", 0)
	must(t, os.Chmod(filepath.Join(onDisk, "pkg", "mod"), 0o555))
	must(t, os.Chmod(filepath.Join(onDisk, "pkg"), 0o555))
	live, mine := tmp(base, "Live1111", month), tmp(base, "Mine1111", month)
	must(t, sandbox.ClaimScratch(live))
	young, old := tmp(base, "Young111", 11*time.Hour), tmp(base, "Old11111", 13*time.Hour)
	stranger := file(t, filepath.Join(base, "not-a-session", "keep"), "x", month)
	report := sweepTmp(ptr("Mine1111"))
	if report.ScratchAbandoned != 3 || report.Errors != 0 || report.LiveScratchBytes < 8192 || !gone(onDisk) ||
		!gone(inState) || !gone(old) || gone(live) || gone(mine) || gone(young) || gone(stranger) {
		t.Error(report)
	}
	// A link in place of the base is not followed.
	outside := t.TempDir()
	victim := tmp(outside, "Victim11", month)
	must(t, os.RemoveAll(base))
	must(t, os.Symlink(outside, base))
	sweepTmp(nil)
	if gone(filepath.Join(victim, "obj.o")) {
		t.Error("the link was followed")
	}
}

func TestProjectTmpBoundaryLinksAndReport(t *testing.T) {
	root := t.TempDir()
	clean := func(now time.Time) (report StorageReport) {
		cleanProjectTmpAt(root, now, &report)
		if report.Errors != 0 {
			t.Error(report)
		}
		return report
	}
	if report := clean(time.Now()); report.Changed() || !gone(filepath.Join(root, ".agent-work")) {
		t.Error("missing paths were created", report)
	}
	tmp := filepath.Join(root, ".agent-work", "tmp")
	now := time.Unix(2_000_000_000, 0)
	for name, at := range map[string]time.Time{"boundary": now.Add(-12 * time.Hour),
		"recent": now.Add(-12*time.Hour + time.Second), "future": now.Add(time.Second)} {
		path := file(t, filepath.Join(tmp, name), "x", 0)
		must(t, os.Chtimes(path, at, at))
	}
	report := clean(now)
	if !gone(filepath.Join(tmp, "boundary")) || gone(filepath.Join(tmp, "recent")) || gone(filepath.Join(tmp, "future")) ||
		report.BytesFreed != 1 || !strings.Contains(StorageSummary(&report), "project temporary") {
		t.Error(report)
	}
	if report := clean(now); report.Changed() {
		t.Error("repeated", report)
	}
	outside := t.TempDir()
	victim := file(t, filepath.Join(outside, "victim"), "keep", 24*time.Hour)
	for _, level := range []string{".agent-work", ".agent-work/tmp", ".agent-work/tmp/link"} {
		root = t.TempDir()
		link := filepath.Join(root, level)
		must(t, os.MkdirAll(filepath.Dir(link), 0o700))
		must(t, os.Symlink(outside, link))
		clean(time.Now())
		if gone(victim) {
			t.Error(level)
		}
	}
	for _, target := range []string{outside, filepath.Join(outside, "missing")} {
		link := filepath.Join(root, ".agent-work", "tmp", "link")
		if err := os.Remove(link); err != nil && !os.IsNotExist(err) {
			t.Fatal(err)
		}
		must(t, os.Symlink(target, link))
		if report := clean(time.Now().Add(24 * time.Hour)); !gone(link) || report.ProjectTmpEntriesDeleted != 1 ||
			report.BytesFreed != 0 || gone(victim) {
			t.Error(target, report)
		}
	}
}

func TestPeriodicCleanupPasses(t *testing.T) {
	state, workspace := t.TempDir(), t.TempDir()
	const month = 30 * 24 * time.Hour
	var session atomic.Value
	session.Store("First111")
	var passes atomic.Int32
	release := make(chan struct{})
	first, second := outputDir(t, state, "First111", "a", month), outputDir(t, state, "Secnd111", "b", month)
	leftover := file(t, filepath.Join(workspace, ".agent-work", "tmp", "old.log"), "old", 24*time.Hour)
	stop, done := make(chan struct{}), make(chan struct{})
	go func() {
		RunPeriodicCleanup(context.Background(), state, workspace, StoragePolicy{},
			func() string { return session.Load().(string) }, 5*time.Millisecond, stop, func(*StorageReport) {
				passes.Add(1)
				<-release
			})
		close(done)
	}()
	wait := func(what string, ready func() bool) {
		t.Helper()
		for deadline := time.Now().Add(5 * time.Second); !ready(); time.Sleep(time.Millisecond) {
			if time.Now().After(deadline) {
				t.Fatal(what)
			}
		}
	}
	wait("first pass", func() bool { return passes.Load() == 1 })
	if gone(first) || !gone(second) || !gone(leftover) {
		t.Error("first pass")
	}
	// The first pass is still in its report, so no second pass starts.
	session.Store("Secnd111")
	third := outputDir(t, state, "Secnd111", "c", month)
	moved := outputDir(t, state, "First111", "d", month)
	time.Sleep(50 * time.Millisecond)
	if passes.Load() != 1 || gone(moved) {
		t.Fatal("a second pass ran")
	}
	release <- struct{}{}
	wait("second pass", func() bool { return passes.Load() == 2 })
	if gone(third) || !gone(moved) || !gone(first) {
		t.Error("protection did not follow the session")
	}
	// The timer waits for the running pass and then stops.
	close(stop)
	close(release)
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("the timer did not stop")
	}
	later := outputDir(t, state, "Other111", "later", month)
	time.Sleep(30 * time.Millisecond)
	if gone(later) {
		t.Error("a stopped timer removed", later)
	}
}

func ptr[T any](value T) *T { return &value }

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}
