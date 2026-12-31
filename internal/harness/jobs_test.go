package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// jobEnvironment runs fixture commands: ok, fail, deadline, panic, and any
// other command waits for release or cancellation.
type jobEnvironment struct {
	sandbox.FakeEnvironment
	started atomic.Int32
}

func (e *jobEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	if operation.Kind != sandbox.OpManagedShell {
		return sandbox.Output{}, errors.New("unexpected operation")
	}
	e.started.Add(1)
	switch operation.Command {
	case "ok":
		return sandbox.Output{Stdout: "done"}, nil
	case "fail":
		return sandbox.Output{ExitCode: 2}, nil
	case "deadline":
		return sandbox.Output{ExitCode: 124, Stderr: "command deadline exceeded"}, nil
	case "panic":
		panic("private backend panic payload")
	}
	<-ctx.Done()
	return sandbox.Output{}, sandbox.ErrCancelled
}

func openTestJobs(t *testing.T, state string, environment sandbox.Environment) *Jobs {
	t.Helper()
	jobs, err := OpenJobs(state, "session", environment)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { must(t, jobs.Shutdown()) })
	return jobs
}

func settle(t *testing.T, jobs *Jobs, id string) protocol.JobSummary {
	t.Helper()
	summary, err := jobs.Wait(context.Background(), "session", id, 10_000)
	if err != nil || liveJob(summary.Status) {
		t.Fatal(id, summary, err)
	}
	return summary
}

// eventually polls a condition with a bound.
func eventually(condition func() bool) bool {
	deadline := time.After(5 * time.Second)
	tick := time.NewTicker(2 * time.Millisecond)
	defer tick.Stop()
	for !condition() {
		select {
		case <-tick.C:
		case <-deadline:
			return false
		}
	}
	return true
}

func TestJobsOutcomesSurviveReopenAndAnnounceOnce(t *testing.T) {
	state, environment := t.TempDir(), &jobEnvironment{}
	jobs := openTestJobs(t, state, environment)
	for _, c := range []struct {
		command string
		status  protocol.JobStatus
	}{{"ok", protocol.JobSucceeded}, {"fail", protocol.JobFailed}, {"deadline", protocol.JobTimedOut}, {"panic", protocol.JobFailed}} {
		if _, err := jobs.Start("session", c.command, c.command, 1000, nil); err != nil {
			t.Fatal(err)
		}
		if got := settle(t, jobs, c.command); got.Status != c.status {
			t.Fatal(c.command, got)
		}
	}
	result, err := jobs.Output("session", "panic")
	if err != nil || result.Output != nil || !strings.Contains(*result.Error, "panicked") || strings.Contains(*result.Error, "private") {
		t.Fatal("panic outcome", result, err)
	}
	// The same identity does not run twice, and other inputs are refused.
	before := environment.started.Load()
	if _, err := jobs.Start("session", "ok", "ok", 1000, nil); err != nil || environment.started.Load() != before {
		t.Fatal("replayed", err)
	}
	if _, err := jobs.Start("session", "ok", "fail", 1000, nil); err == nil {
		t.Fatal("identity reused")
	}
	if _, err := OpenJobs(state, "session", environment); err == nil {
		t.Fatal("second writer opened the session")
	}
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if _, err := jobs.List("session"); err == nil {
		t.Fatal("closed session accepted")
	}
	reopened := openTestJobs(t, state, environment)
	claimed, err := reopened.ClaimCompletions("session")
	if err != nil || len(claimed) != 4 || claimed[0].Sequence != 1 || claimed[3].Sequence != 4 {
		t.Fatal(claimed, err)
	}
	if again, err := reopened.ClaimCompletions("session"); err != nil || len(again) != 0 {
		t.Fatal(again, err)
	}
}

func TestJobsCancelDependenciesLimitsAndShutdown(t *testing.T) {
	state, environment := t.TempDir(), &jobEnvironment{}
	jobs := openTestJobs(t, state, environment)
	start := func(id string, dependsOn ...string) {
		t.Helper()
		if _, err := jobs.Start("session", id, "wait", 60_000, dependsOn); err != nil {
			t.Fatal(err)
		}
	}
	for _, check := range []struct {
		id        string
		dependsOn []string
		part      string
	}{{"self", []string{"self"}, "itself"}, {"x", []string{"none"}, "unknown id"}, {"bad id", nil, "safe characters"}} {
		_, err := jobs.Start("session", check.id, "wait", 1, check.dependsOn)
		refused(t, err, check.part)
	}
	start("base")
	start("child", "base")
	if _, err := jobs.Cancel("session", "base"); err != nil {
		t.Fatal(err)
	}
	if got := settle(t, jobs, "base"); got.Status != protocol.JobCancelled {
		t.Fatal(got)
	}
	if got := settle(t, jobs, "child"); got.Status != protocol.JobBlocked {
		t.Fatal(got)
	}
	_, err := jobs.Start("session", "late", "wait", 1, []string{"base"})
	refused(t, err, "already ended as Cancelled")
	for index := range protocol.MaxRunningJobs {
		start(fmt.Sprintf("job%d", index))
	}
	_, err = jobs.Start("session", "extra", "wait", 1, nil)
	refused(t, err, "at most 10 jobs")
	for index := range protocol.MaxRunningServices {
		if _, err := jobs.StartService("session", fmt.Sprintf("service%d", index), "wait"); err != nil {
			t.Fatal(err)
		}
	}
	_, err = jobs.StartService("session", "extra", "wait")
	refused(t, err, "at most 5 services")
	stopped, err := jobs.StopAllServices()
	if err != nil || len(stopped) != 5 {
		t.Fatal(stopped, err)
	}
	if err := jobs.CancelRunning(); err != nil {
		t.Fatal(err)
	}
	// Services have no worker wait in CancelRunning after their cancellation.
	if !eventually(func() bool {
		list, _ := jobs.List("session")
		for _, job := range list {
			if liveJob(job.Status) {
				return false
			}
		}
		return true
	}) {
		t.Fatal("still live")
	}
	// A session switch stops the jobs of the earlier session.
	start("switched")
	if err := jobs.Select("other"); err != nil {
		t.Fatal(err)
	}
	if _, err := jobs.List("session"); err == nil {
		t.Fatal("stale session accepted")
	}
	saved, err := SavedJobOutput(state, "session", "switched")
	if err != nil || saved.Job.Status != protocol.JobCancelled {
		t.Fatal(saved, err)
	}
}

func TestJobsRestoreInterruptsAndProtectsStorage(t *testing.T) {
	state, environment := t.TempDir(), &jobEnvironment{}
	store, _, err := openJobStore(state, "session")
	if err != nil {
		t.Fatal(err)
	}
	for id, status := range map[string]protocol.JobStatus{"running": protocol.JobRunning, "stalled": protocol.JobStalled} {
		record := jobRecord{SessionID: "session", ID: id, Command: "x", TimeoutMS: 1, Status: status, Delivery: deliveryNone}
		if err := store.save(&record); err != nil {
			t.Fatal(err)
		}
		// A reused identifier: this process, with another start time.
		must(t, os.WriteFile(store.liveBase(id)+".pid", []byte(strconv.Itoa(os.Getpid())), 0o600))
		must(t, os.WriteFile(store.liveBase(id)+".start", []byte("1"), 0o600))
		must(t, os.WriteFile(store.liveBase(id)+".stdout", []byte("partial"), 0o600))
	}
	saved, err := SavedJobOutput(state, "session", "running")
	if err != nil || !strings.Contains(string(mustJSON(saved.Output)), "partial") {
		t.Fatal(saved, err)
	}
	must(t, store.close())
	jobs := openTestJobs(t, state, environment)
	for _, id := range []string{"running", "stalled"} {
		if got, err := jobs.Status("session", id); err != nil || got.Status != protocol.JobInterrupted {
			t.Fatal(got, err)
		}
	}
	if environment.started.Load() != 0 {
		t.Fatal("job replayed")
	}
	must(t, jobs.Shutdown())
	record := filepath.Join(state, "jobs", "session", "running.json")
	must(t, os.Chmod(record, 0o644))
	if _, err := OpenJobs(state, "session", environment); err == nil {
		t.Fatal("public record accepted")
	}
	if list, err := ListSavedJobs(state, nil); err != nil || len(list) != 1 {
		t.Fatal(list, err)
	}
	must(t, os.Chmod(record, 0o600))
	must(t, os.Chmod(filepath.Join(state, "jobs", "session"), 0o755))
	if _, err := OpenJobs(state, "session", environment); err == nil {
		t.Fatal("public directory accepted")
	}
}

func TestJobsEvictOnlyAnnouncedRecords(t *testing.T) {
	state := t.TempDir()
	store, _, err := openJobStore(state, "session")
	if err != nil {
		t.Fatal(err)
	}
	for index := range maxJobRecords + 1 {
		record := jobRecord{SessionID: "session", ID: fmt.Sprintf("j%03d", index), Command: "x", TimeoutMS: 1,
			Status: protocol.JobSucceeded, Sequence: uint64(index + 1), FinishedAt: models.Now() - 200 + uint64(index),
			Notified: index == 1, Output: &sandbox.Output{}, Delivery: deliveryNone}
		if err := store.save(&record); err != nil {
			t.Fatal(err)
		}
	}
	must(t, store.close())
	jobs := openTestJobs(t, state, &jobEnvironment{})
	list, _ := jobs.List("session")
	if len(list) != maxJobRecords {
		t.Fatal(len(list))
	}
	if _, err := jobs.Status("session", "j001"); err == nil {
		t.Fatal("wrong record evicted")
	}
	_, err = jobs.Start("session", "new", "ok", 1, nil)
	refused(t, err, "history limit")
	if _, err := jobs.ClaimCompletions("session"); err != nil {
		t.Fatal(err)
	}
	if _, err := jobs.Start("session", "new", "ok", 1, nil); err != nil {
		t.Fatal(err)
	}
}

type jobToolFixture interface {
	Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error)
}

func TestJobToolsValidateAndAuthorize(t *testing.T) {
	environment := &jobEnvironment{}
	jobs := openTestJobs(t, t.TempDir(), environment)
	exec := policy.NewToolPolicy(policy.ModeExec, "jobs", "service", "bash")
	budget := new(atomic.Uint64)
	budget.Store(10)
	job, service := NewJobTool(jobs, exec, budget), NewServiceTool(jobs, exec)
	run := func(tool jobToolFixture, args string) (string, error) {
		return tool.Execute(context.Background(), jsontext.Value(args), nil)
	}
	out, err := run(job, `{"action":"start","id":"a","command":"ok","timeout_ms":1000}`)
	if err != nil || !strings.Contains(out, `"status":"succeeded"`) || !strings.Contains(out, `"stdout":"done"`) || !strings.Contains(out, "job budget") {
		t.Fatal(out, err)
	}
	for args, part := range map[string]string{
		`{"action":"wait","id":"a"}`:                                 "not an action",
		`{"action":"list","id":"a"}`:                                 "does not accept id",
		`{"action":"status","id":"a","command":"x"}`:                 "accepted fields: action, id",
		`{"action":"status"}`:                                        "non-empty id",
		`{"action":"start","id":"b"}`:                                "non-empty command",
		`{"action":"start","id":"b","command":"ok","timeout_ms":-1}`: "between 1 and 86400000",
		`{"action":"list","session":"other"}`:                        "binds the active session",
		`{"action":"list","extra":true}`:                             "unknown field",
	} {
		_, err := run(job, args)
		refused(t, err, part)
	}
	if _, err := run(service, `{"action":"start","id":"s","command":"wait"}`); err != nil {
		t.Fatal(err)
	}
	for args, part := range map[string]string{
		`{"action":"output","id":"a"}`:           "is a job",
		`{"action":"list","id":"s"}`:             "does not accept id",
		`{"action":"start","id":"t","all":true}`: "only for stop",
		`{"action":"stop","id":"s","all":true}`:  "not both",
		`{"action":"restart","id":"s"}`:          "unknown service",
	} {
		_, err := run(service, args)
		refused(t, err, part)
	}
	if out, err := run(service, `{"action":"stop","all":true}`); err != nil || !strings.Contains(out, `"id":"s"`) {
		t.Fatal(out, err)
	}
	// The stopped service may reach the backend late. Wait for its call, so
	// that it does not count as a denied start.
	if !eventually(func() bool { return environment.started.Load() == 2 }) {
		t.Fatal("backend calls", environment.started.Load())
	}
	for _, denied := range []policy.ToolPolicy{
		policy.NewToolPolicy(policy.ModePlan, "jobs", "service", "bash"),
		policy.NewToolPolicy(policy.ModeExec, "jobs", "service"),
	} {
		before := environment.started.Load()
		_, err := run(NewJobTool(jobs, denied, nil), `{"action":"start","id":"z","command":"ok"}`)
		if !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(err)
		}
		_, err = run(NewServiceTool(jobs, denied), `{"action":"start","id":"z","command":"ok"}`)
		if !errors.Is(err, sandbox.ErrDenied) || environment.started.Load() != before {
			t.Fatal("denied start ran", err)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	before := environment.started.Load()
	go func() {
		eventually(func() bool { return environment.started.Load() > before })
		cancel()
	}()
	_, err = job.Execute(ctx, jsontext.Value(`{"action":"start","id":"c","command":"wait"}`), nil)
	if !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatal(err)
	}
	if got := settle(t, jobs, "c"); got.Status != protocol.JobCancelled {
		t.Fatal(got)
	}
}

func TestJobsStopRealProcessGroups(t *testing.T) {
	environment, err := (&sandbox.DirectBackend{}).Create(context.Background(),
		sandbox.Profile{Workspace: t.TempDir(), Scratch: filepath.Join(t.TempDir(), "scratch")})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { must(t, environment.Shutdown()) }()
	jobs := openTestJobs(t, t.TempDir(), environment)
	// The group keeps a child that only a signal can end.
	if _, err := jobs.StartService("session", "real", "echo ready; tail -f /dev/null & wait"); err != nil {
		t.Fatal(err)
	}
	var pid int
	if !eventually(func() bool {
		var ok bool
		pid, _, ok = jobs.active().store.recordedGroup("real")
		return ok
	}) || !sandbox.GroupAlive(pid) {
		t.Fatal("no process group")
	}
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if !eventually(func() bool { return !sandbox.GroupAlive(pid) }) {
		t.Fatal("process group survived shutdown")
	}
}

func TestJobRecordsMatchRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	rustState, goState := t.TempDir(), t.TempDir()
	steps := []map[string]any{{"id": "good", "exit": 0}, {"id": "bad", "exit": 3}}
	oracle.exchange(t, map[string]any{"op": "jobs", "root": rustState, "session": "session", "steps": steps})
	jobs := openTestJobs(t, rustState, &jobEnvironment{})
	claimed, err := jobs.ClaimCompletions("session")
	if err != nil || len(claimed) != 0 {
		t.Fatal("Rust already announced these", claimed, err)
	}
	if got, err := jobs.Status("session", "bad"); err != nil || got.Status != protocol.JobFailed || *got.ExitCode != 3 {
		t.Fatal(got, err)
	}
	own := openTestJobs(t, goState, &jobEnvironment{})
	for _, command := range []string{"ok", "fail"} {
		if _, err := own.Start("session", command, command, 1000, nil); err != nil {
			t.Fatal(err)
		}
		settle(t, own, command)
	}
	must(t, own.Shutdown())
	response, ok := parseObject(oracle.exchange(t, map[string]any{"op": "jobs", "root": goState, "session": "session", "steps": []any{}}))
	if !ok {
		t.Fatal("oracle response")
	}
	claimedRust, ok := parseArray(response["claimed"])
	if !ok || len(claimedRust) != 2 {
		t.Fatal("Rust did not load Go records", response)
	}
	list, err := ListSavedJobs(goState, nil)
	if err != nil {
		t.Fatal(err)
	}
	if !jsonEqual(mustJSON(list), response["saved"]) {
		t.Fatalf("saved rows differ\ngo   %s\nrust %s", mustJSON(list), response["saved"])
	}
	outputs, _ := parseObject(response["outputs"])
	for _, command := range []string{"ok", "fail"} {
		detail, err := SavedJobOutput(goState, "session", command)
		if err != nil {
			t.Fatal(err)
		}
		if !jsonEqual(mustJSON(detail), outputs[command]) {
			t.Fatalf("saved output differs\ngo   %s\nrust %s", mustJSON(detail), outputs[command])
		}
	}
}

func TestStalledJobsStayLive(t *testing.T) {
	environment := &jobEnvironment{}
	jobs := openTestJobs(t, t.TempDir(), environment)
	if _, err := jobs.Start("session", "quiet", "wait", 60_000, nil); err != nil {
		t.Fatal(err)
	}
	// Old live output makes the job silent. The fixture writes none itself.
	output := jobs.active().store.liveBase("quiet") + ".stdout"
	if err := os.WriteFile(output, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	old := time.Now().Add(-jobSilence - time.Minute)
	if err := os.Chtimes(output, old, old); err != nil {
		t.Fatal(err)
	}
	if got, err := jobs.Status("session", "quiet"); err != nil || got.Status != protocol.JobStalled {
		t.Fatal(got, err)
	}
	if claimed, err := jobs.ClaimCompletions("session"); err != nil || len(claimed) != 0 {
		t.Fatal("a stall consumed the completion notice", claimed, err)
	}
	if err := jobs.CancelRunning(); err != nil {
		t.Fatal(err)
	}
	if got := settle(t, jobs, "quiet"); got.Status != protocol.JobCancelled {
		t.Fatal(got)
	}
	if claimed, err := jobs.ClaimCompletions("session"); err != nil || len(claimed) != 1 {
		t.Fatal(claimed, err)
	}
}

// A stop asks a group to end before it kills it, and a job that listened on a
// port tells the model to use a service.
func TestCancelledJobsStopGracefullyAndNameTheirPort(t *testing.T) {
	workspace := t.TempDir()
	environment, err := (&sandbox.DirectBackend{}).Create(context.Background(),
		sandbox.Profile{Workspace: workspace, Scratch: filepath.Join(t.TempDir(), "scratch")})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { must(t, environment.Shutdown()) }()
	jobs := openTestJobs(t, t.TempDir(), environment)
	exists := func(name string) bool { _, err := os.Stat(filepath.Join(workspace, name)); return err == nil }
	cancel := func(id, command, ready string) protocol.JobSummary {
		t.Helper()
		if _, err := jobs.Start("session", id, command, 60_000, nil); err != nil {
			t.Fatal(err)
		}
		if !eventually(func() bool { return exists(ready) }) {
			t.Fatal("not ready", id)
		}
		if _, err := jobs.Cancel("session", id); err != nil {
			t.Fatal(err)
		}
		return settle(t, jobs, id)
	}
	trapped := cancel("trap", "trap 'echo done >marker; exit 0' TERM; echo >ready; while :; do sleep 0.05; done", "ready")
	if trapped.Status != protocol.JobCancelled || !exists("marker") {
		t.Fatal("the trap did not run", trapped)
	}
	listener := `python3 -c 'import socket,time
s=socket.socket(); s.bind(("127.0.0.1",0)); s.listen(); open("port","w").write(str(s.getsockname()[1])); time.sleep(60)'`
	cancel("listener", listener, "port")
	port, err := os.ReadFile(filepath.Join(workspace, "port"))
	if err != nil || len(port) == 0 {
		t.Fatal(err)
	}
	result, err := jobs.Output("session", "listener")
	if err != nil || result.Error == nil || !strings.Contains(*result.Error, string(port)) || !strings.Contains(*result.Error, "service start") {
		t.Fatal(result, err)
	}
}

func TestJobsDropExpiredAndUnreadableRecords(t *testing.T) {
	state := t.TempDir()
	store, _, err := openJobStore(state, "session")
	if err != nil {
		t.Fatal(err)
	}
	for id, finished := range map[string]uint64{"old": models.Now() - jobRetention - 60, "new": models.Now()} {
		record := jobRecord{SessionID: "session", ID: id, Command: "x", TimeoutMS: 1, Status: protocol.JobSucceeded,
			Sequence: 1, FinishedAt: finished, Output: &sandbox.Output{}, Delivery: deliveryNone}
		if id == "new" {
			record.Sequence = 2
		}
		if err := store.save(&record); err != nil {
			t.Fatal(err)
		}
	}
	must(t, store.close())
	directory := filepath.Join(state, "jobs", "session")
	for name, content := range map[string]string{"broken.json": "{", "other.json": `{"id":"mismatch"}`} {
		if err := os.WriteFile(filepath.Join(directory, name), []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Symlink(filepath.Join(directory, "new.json"), filepath.Join(directory, "linked.json")); err != nil {
		t.Fatal(err)
	}
	list, err := ListSavedJobs(state, nil)
	if err != nil || len(list) != 1 || list[0].ID != "new" {
		t.Fatal("listing", list, err)
	}
}
