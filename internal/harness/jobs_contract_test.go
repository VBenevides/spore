package harness

import (
	"context"
	"os"
	"os/exec"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// workerEnvironment exits the worker goroutine or waits for release.
type workerEnvironment struct {
	sandbox.FakeEnvironment
	release chan struct{}
}

func (e *workerEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Command == "goexit" {
		runtime.Goexit()
	}
	select {
	case <-e.release:
		return sandbox.Output{Stdout: "done"}, nil
	case <-ctx.Done():
		return sandbox.Output{}, sandbox.ErrCancelled
	}
}

func ageJobOutput(t *testing.T, store *jobStore, id string, age time.Duration) {
	t.Helper()
	stamp := time.Now().Add(-age)
	for _, stream := range []string{".stdout", ".stderr"} {
		path := store.liveBase(id) + stream
		must(t, os.WriteFile(path, []byte("out"), 0o600))
		must(t, os.Chtimes(path, stamp, stamp))
	}
}

func TestJobStoppedWorkerFailsAndStalledJobCanSucceed(t *testing.T) {
	environment := &workerEnvironment{release: make(chan struct{})}
	jobs := openTestJobs(t, t.TempDir(), environment)
	for _, id := range []string{"quiet", "live"} {
		_, err := jobs.Start("session", id, "wait", 86_400_000, nil)
		must(t, err)
	}
	_, err := jobs.Start("session", "stopped", "goexit", 86_400_000, nil)
	must(t, err)
	if got := settle(t, jobs, "stopped"); got.Status != protocol.JobFailed || got.ExitCode != nil {
		t.Fatal(got)
	}
	result, err := jobs.Output("session", "stopped")
	if err != nil || result.Error == nil || !strings.Contains(*result.Error, "job worker stopped") {
		t.Fatal(result, err)
	}
	ageJobOutput(t, jobs.active().store, "quiet", jobSilence+time.Minute)
	if got, err := jobs.Status("session", "quiet"); err != nil || got.Status != protocol.JobStalled {
		t.Fatal(got, err)
	}
	if got, err := jobs.Status("session", "live"); err != nil || got.Status != protocol.JobRunning {
		t.Fatal(got, err)
	}
	close(environment.release)
	if !eventually(func() bool {
		got, err := jobs.Status("session", "quiet")
		return err == nil && got.Status == protocol.JobSucceeded
	}) {
		t.Fatal("the stalled job did not succeed")
	}
	result, err = jobs.Output("session", "quiet")
	if err != nil || result.Error != nil {
		t.Fatal("a clean exit kept the stall notice", *result.Error, err)
	}
}

// reconcileSession holds records without a worker.
func reconcileSession(t *testing.T) (*sessionJobs, func(id string, status protocol.JobStatus, kind protocol.JobKind) *jobEntry) {
	store, _, err := openJobStore(t.TempDir(), "session")
	must(t, err)
	t.Cleanup(func() { must(t, store.close()) })
	s := &sessionJobs{id: "session", store: store, entries: map[string]*jobEntry{}, notify: func() {}}
	return s, func(id string, status protocol.JobStatus, kind protocol.JobKind) *jobEntry {
		record := jobRecord{SessionID: "session", ID: id, Command: "sleep 300", TimeoutMS: 86_400_000,
			Status: status, Kind: kind, Delivery: deliveryNone}
		if kind == protocol.KindService {
			record.TimeoutMS = 0
		}
		if status != protocol.JobRunning {
			message := "cancelled by the user"
			record.Error, record.Sequence, record.FinishedAt = &message, 1, uint64(time.Now().Unix())
		}
		must(t, store.save(&record))
		ctx, cancel := context.WithCancel(context.Background())
		t.Cleanup(cancel)
		s.entries[id] = &jobEntry{record: record, ctx: ctx, cancel: cancel}
		return s.entries[id]
	}
}

func TestJobDeadOrReusedGroupFailsOnce(t *testing.T) {
	child := exec.Command("sleep", "300")
	child.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	must(t, child.Start())
	defer func() {
		testutil.Check(t, child.Process.Kill())
		// Discarded on purpose: Wait reports the kill.
		_ = child.Wait()
	}()
	pid := child.Process.Pid
	ticks, ok := sandbox.GroupStartTicks(pid)
	if !ok {
		t.Fatal("no start time")
	}
	s, add := reconcileSession(t)
	entries := map[string]*jobEntry{}
	for id, start := range map[string]uint64{"live": ticks, "reused": 1, "nopid": 0} {
		entries[id] = add(id, protocol.JobRunning, protocol.KindJob)
		if id == "nopid" {
			continue
		}
		must(t, os.WriteFile(s.store.liveBase(id)+".pid", []byte(strconv.Itoa(pid)), 0o600))
		must(t, os.WriteFile(s.store.liveBase(id)+".start", []byte(strconv.FormatUint(start, 10)), 0o600))
	}
	s.reconcile()
	s.reconcile()
	reused := entries["reused"]
	if entries["live"].record.Status != protocol.JobRunning || entries["nopid"].record.Status != protocol.JobRunning ||
		reused.record.Status != protocol.JobFailed || reused.record.Sequence != 1 || s.sequence != 1 {
		t.Fatal(entries["live"].record.Status, reused.record, s.sequence)
	}
	// A worker that still owns the job reports the outcome itself.
	reused.record.Status, reused.record.Sequence, reused.done = protocol.JobRunning, 0, make(chan struct{})
	reused.ctx, reused.cancel = context.WithCancel(context.Background())
	defer reused.cancel()
	s.reconcile()
	if reused.record.Status != protocol.JobRunning || reused.cancelled() {
		t.Fatal(reused.record)
	}
}

func TestJobSilenceStallsOnceAndStopsAfterTheLimit(t *testing.T) {
	s, add := reconcileSession(t)
	silent := add("silent", protocol.JobRunning, protocol.KindJob)
	done := add("done", protocol.JobCancelled, protocol.KindJob)
	service := add("service", protocol.JobRunning, protocol.KindService)
	for id := range s.entries {
		ageJobOutput(t, s.store, id, jobSilence+time.Minute)
	}
	s.reconcile()
	if silent.record.Status != protocol.JobStalled || silent.record.Error == nil || !strings.Contains(*silent.record.Error, "no output") ||
		done.record.Status != protocol.JobCancelled || done.record.Sequence != 1 || service.record.Status != protocol.JobRunning {
		t.Fatal(silent.record, done.record, service.record)
	}
	notice := silent.record.Error
	s.reconcile()
	if silent.record.Error != notice || silent.cancelled() {
		t.Fatal("second notice or early stop")
	}
	ageJobOutput(t, s.store, "silent", 0)
	s.reconcile()
	if silent.record.Status != protocol.JobRunning || silent.record.Error != nil {
		t.Fatal(silent.record)
	}
	ageJobOutput(t, s.store, "silent", jobStallKill+time.Minute)
	s.reconcile()
	s.reconcile()
	if !silent.cancelled() {
		t.Fatal("a silent job was not stopped")
	}
}
