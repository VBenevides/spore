package harness

import (
	"errors"
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestJobStoreCloseIsIdempotentAndReleasesLock(t *testing.T) {
	state := t.TempDir()
	store, _, err := openJobStore(state, "session")
	must(t, err)
	must(t, store.close())
	must(t, store.close())
	reopened, _, err := openJobStore(state, "session")
	must(t, err)
	must(t, reopened.close())
}

func TestJobStoreFailedPublishRemovesTemporaryRecord(t *testing.T) {
	store, _, err := openJobStore(t.TempDir(), "session")
	must(t, err)
	defer func() { must(t, store.close()) }()
	path := filepath.Join(store.root, "blocked.json")
	must(t, os.Mkdir(path, 0o700))
	must(t, os.WriteFile(filepath.Join(path, "kept"), []byte("original"), 0o600))
	record := jobRecord{SessionID: "session", ID: "blocked", Command: "true", TimeoutMS: 1,
		Status: protocol.JobSucceeded, Sequence: 1, Output: &sandbox.Output{}, Delivery: deliveryNone}
	if err := store.save(&record); err == nil {
		t.Fatal("record replaced a non-empty directory")
	}
	pending, err := filepath.Glob(filepath.Join(store.root, ".job-*"))
	must(t, err)
	if len(pending) != 0 {
		t.Fatal("failed publication left a temporary record", pending)
	}
	data, err := os.ReadFile(filepath.Join(path, "kept"))
	must(t, err)
	if string(data) != "original" {
		t.Fatal("failed publication changed existing storage")
	}
}

func TestJobStartRejectsUnclearableLiveOutputBeforeExecution(t *testing.T) {
	environment := &jobEnvironment{}
	jobs, err := OpenJobs(t.TempDir(), "session", environment)
	must(t, err)
	var cleanupFailure error
	t.Cleanup(func() {
		if err := jobs.Shutdown(); !errors.Is(err, cleanupFailure) {
			t.Errorf("shutdown error = %v, want live cleanup failure %v", err, cleanupFailure)
		}
	})
	store := jobs.active().store
	must(t, store.clearLive("absent"))
	base := store.liveBase("blocked")
	must(t, os.Mkdir(base+".stdout", 0o700))
	must(t, os.WriteFile(filepath.Join(base+".stdout", "kept"), []byte("obstacle"), 0o600))
	must(t, os.WriteFile(base+".stderr", []byte("stale output"), 0o600))
	_, cleanupFailure = jobs.Start("session", "blocked", "ok", 1000, nil)
	if cleanupFailure == nil {
		t.Fatal("job started with stale live output")
	}
	if environment.started.Load() != 0 {
		t.Fatal("cleanup failure allowed backend execution")
	}
	if _, err := os.Stat(base + ".stderr"); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("cleanup stopped before attempting the other live files", err)
	}
	if _, err := os.Stat(filepath.Join(store.root, "blocked.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("failed cleanup published a running job", err)
	}
	if _, err := jobs.List("session"); err == nil {
		t.Fatal("cleanup failure did not stop the session")
	}
}
