package harness

import (
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// shellJobs runs jobs with a real host shell.
func shellJobs(t *testing.T) (*Jobs, string, string) {
	t.Helper()
	workspace, state := t.TempDir(), t.TempDir()
	environment, err := (&sandbox.DirectBackend{}).Create(context.Background(),
		sandbox.Profile{Workspace: workspace, Scratch: filepath.Join(t.TempDir(), "scratch")})
	must(t, err)
	t.Cleanup(func() { must(t, environment.Shutdown()) })
	return openTestJobs(t, state, environment), workspace, state
}

func runJob(t *testing.T, jobs *Jobs, id, command string, timeout uint64) (protocol.JobSummary, JobResult) {
	t.Helper()
	_, err := jobs.Start("session", id, command, timeout, nil)
	must(t, err)
	summary := settle(t, jobs, id)
	result, err := jobs.Output("session", id)
	must(t, err)
	return summary, result
}

const largeOutput = `printf 'HEAD-MARK\n'; head -c 200000 /dev/zero | tr '\0' x; printf '\nTAIL-MARK-END\n'`

func TestJobToolReturnsBoundedRealOutput(t *testing.T) {
	jobs, _, _ := shellJobs(t)
	tool := NewJobTool(jobs, policy.NewToolPolicy(policy.ModeExec, "jobs", "bash"), nil)
	run := func(id, command string, timeout int) map[string]jsontext.Value {
		t.Helper()
		out, err := tool.Execute(t.Context(), jsontext.Value(mustJSON(map[string]any{"action": "start", "id": id, "command": command, "timeout_ms": timeout})), nil)
		must(t, err)
		object, ok := parseObject([]byte(out))
		if !ok || strings.Contains(out, "Full output:") {
			t.Fatal(out)
		}
		return object
	}
	for id, exit := range map[string]string{"success": "0", "failure": "7"} {
		got := run(id, "printf 'café'; printf diagnostic >&2; exit "+exit, 1000)
		output := string(got["output"])
		if string(got["session_id"]) != `"session"` || string(got["exit_code"]) != exit || string(got["truncated"]) != "false" ||
			!strings.Contains(output, `"café"`) || !strings.Contains(output, `"diagnostic"`) || got["error"] != nil && string(got["error"]) != "null" {
			t.Fatal(id, got)
		}
	}
	bounded := run("bounded", largeOutput, 10_000)
	output, _ := parseObject(bounded["output"])
	var stdout string
	must(t, json.Unmarshal(output["stdout"], &stdout))
	if string(bounded["truncated"]) != "true" || !strings.HasPrefix(stdout, "HEAD-MARK\n") || !strings.HasSuffix(stdout, "TAIL-MARK-END\n") ||
		!strings.Contains(stdout, "[output truncated:") || len(stdout) > 32_768+128 {
		t.Fatal(len(stdout), string(bounded["truncated"]))
	}
	deadline := run("deadline", "sleep 10", 200)
	if string(deadline["status"]) != `"timed_out"` || string(deadline["exit_code"]) != "124" {
		t.Fatal(deadline)
	}
	partial, result := runJob(t, jobs, "partial", "printf before; sleep 10", 200)
	if partial.Status != protocol.JobTimedOut || result.Output.Stdout != "before" || !strings.Contains(result.Output.Stderr, "deadline") {
		t.Fatal(partial, result.Output)
	}
	for _, c := range []struct {
		id, command string
		status      protocol.JobStatus
		exit        int32
	}{{"self", "exit 124", protocol.JobFailed, 124}, {"interrupt", "exit 130", protocol.JobCancelled, 130}, {"killed", "kill -9 $$", protocol.JobFailed, 137}} {
		if got, _ := runJob(t, jobs, c.id, c.command, 1000); got.Status != c.status || got.ExitCode == nil || *got.ExitCode != c.exit {
			t.Fatal(c.id, got)
		}
	}
}

func TestJobTimeoutRangeDefinitionAndBudget(t *testing.T) {
	jobs := openTestJobs(t, t.TempDir(), &jobEnvironment{})
	budget := new(atomic.Uint64)
	tool := NewJobTool(jobs, policy.NewToolPolicy(policy.ModeExec, "jobs", "bash"), budget)
	run := func(id string, fields string) (string, error) {
		return tool.Execute(t.Context(), jsontext.Value(fmt.Sprintf(`{"action":"start","id":%q,"command":"ok"%s}`, id, fields)), nil)
	}
	for id, value := range map[string]string{"one": "1", "hour": "3600000", "day": "86400000"} {
		out, err := run(id, `,"timeout_ms":`+value)
		if err != nil || strings.Contains(out, "warning") {
			t.Fatal(out, err)
		}
	}
	for _, value := range []string{"86400001", "0", "-1", "-9223372036854775808"} {
		_, err := run("bad", `,"timeout_ms":`+value)
		refused(t, err, "between 1 and 86400000")
	}
	_, err := jobs.Wait(t.Context(), "session", "one", MaxJobWaitMS+1)
	refused(t, err, "job wait must be at most 3600000 milliseconds")
	for _, c := range []struct {
		id, fields string
		budget     uint64
		warns      bool
	}{{"default", "", 3_600_000, false}, {"equal", `,"timeout_ms":1000`, 1000, false}, {"above", `,"timeout_ms":2000`, 1000, true}} {
		budget.Store(c.budget)
		out, err := run(c.id, c.fields)
		if err != nil || strings.Contains(out, "above") != c.warns || !strings.Contains(out, `"status":"succeeded"`) {
			t.Fatal(c.id, out, err)
		}
	}
	_, err = run("objective", `,"objective":"work"`)
	refused(t, err, "unknown field")
	_, err = run("approve", `,"approve":true`)
	refused(t, err, "unknown field")
	_, err = tool.Execute(t.Context(), jsontext.Value(`{"action":"status","id":"missing"}`), nil)
	refused(t, err, "job missing does not exist in session session")
	definition := tool.Definition()
	schema := string(mustJSON(definition.Parameters))
	if tool.ReadOnly() || len(mustJSON(definition)) > 900 || !strings.Contains(definition.Description, "start requires id/command") ||
		!strings.Contains(schema, `"required":["action"]`) || !strings.Contains(schema, "86400000") || !strings.Contains(schema, "600000") ||
		strings.Contains(schema, "wait") || strings.Contains(definition.Description, "session session") {
		t.Fatal(len(mustJSON(definition)), definition.Description, schema)
	}

	config := DefaultConfig()
	config.Tools = []string{"jobs"}
	if config.Validate() == nil || !slices.Contains(DefaultConfig().Tools, "jobs") || !slices.Equal(DefaultConfig().Tools, protocol.DefaultTools) {
		t.Fatal("jobs need bash and are a default")
	}
	want := []string{"read", "search", "write", "edit", "bash", "jobs", "service"}
	if !slices.Equal(protocol.MinimalToolChoices, want) {
		t.Fatal(protocol.MinimalToolChoices)
	}
	config = DefaultConfig()
	config.Tools = slices.Clone(want)
	if err := config.Validate(); err != nil || slices.Contains(config.EffectiveDeferredTools(), "jobs") || slices.Contains(config.EffectiveDeferredTools(), "service") {
		t.Fatal(err, config.EffectiveDeferredTools())
	}
	config.Tools = []string{"read", "jobs"}
	refused(t, config.Validate(), "managed jobs require enabled bash")
}

// savedRecord writes a finished job that ended at the given time.
func savedRecord(t *testing.T, state, session, id string, finished, sequence uint64) {
	t.Helper()
	directory := filepath.Join(state, "jobs", session)
	must(t, os.MkdirAll(directory, 0o700))
	must(t, os.WriteFile(filepath.Join(directory, id+".json"), fmt.Appendf(nil,
		`{"session_id":%q,"id":%q,"command":"printf %s","timeout_ms":1000,"status":"succeeded","sequence":%d,"started_at":%d,"finished_at":%d,"output":{"stdout":"","stderr":"","exit_code":0,"truncated":false},"error":null}`,
		session, id, id, sequence, finished, finished), 0o600))
}

func TestJobListingFiltersBoundsAndExpires(t *testing.T) {
	state, now := t.TempDir(), models.Now()
	base := now - 3600
	listed := func(session *string) []protocol.JobEntry {
		t.Helper()
		list, err := ListSavedJobs(state, session)
		must(t, err)
		return list
	}
	savedRecord(t, state, "session-one", "build", base, 1)
	savedRecord(t, state, "session-two", "test", base+1, 1)
	savedRecord(t, state, "session-one", "old", now-2*jobRetention, 2)
	savedRecord(t, state, "session-two", "stale", now-2*jobRetention, 2)
	if all := listed(nil); len(all) != 2 || all[0].ID != "test" || all[1].StartedAt == 0 || all[1].FinishedAt < all[1].StartedAt {
		t.Fatal(all)
	}
	if one := listed(strPtr("session-one")); len(one) != 1 || one[0].ID != "build" || len(listed(strPtr("missing"))) != 0 {
		t.Fatal(one)
	}
	for _, name := range []string{"session-one/old.json", "session-two/stale.json"} {
		if _, err := os.Stat(filepath.Join(state, "jobs", name)); err == nil {
			t.Fatal("expired record kept", name)
		}
	}
	if _, err := ListSavedJobs(state, strPtr("../escape")); err == nil {
		t.Fatal("escape accepted")
	}
	if _, err := os.Stat(filepath.Join(state, "jobs", "session-one", "lock")); err == nil {
		t.Fatal("listing created the writer lock")
	}
	savedRecord(t, state, "session-one", "old2", now-2*jobRetention, 3)
	jobs, err := OpenJobs(state, "session-one", &jobEnvironment{})
	must(t, err)
	must(t, jobs.Shutdown())
	if _, err := os.Stat(filepath.Join(state, "jobs", "session-one", "old2.json")); err == nil {
		t.Fatal("open kept an expired record")
	}

	state = t.TempDir()
	for index := range 1100 {
		savedRecord(t, state, fmt.Sprintf("session-%03d", index%12), fmt.Sprintf("job-%04d", index), base+uint64(index), 1)
	}
	if all := listed(nil); len(all) != 1024 || all[0].ID != "job-1099" || all[1023].ID != "job-0076" {
		t.Fatal(len(all))
	}
	state = t.TempDir()
	for index := range 260 {
		savedRecord(t, state, fmt.Sprintf("session-%03d", index), "job", base+uint64(index), 1)
	}
	if all := listed(nil); len(all) != 256 {
		t.Fatal(len(all))
	}
}

func TestJobHistoryCapacityAndOldRecords(t *testing.T) {
	now := models.Now() - 60
	state := t.TempDir()
	savedRecord(t, state, "session", "finished", now, 128)
	must(t, os.WriteFile(filepath.Join(state, "jobs", "session", "pending.json"), []byte(
		`{"session_id":"session","id":"pending","command":"ok","timeout_ms":1000,"status":"running","sequence":0,"output":null,"error":null,"owner_turn":"turn-1","delivery":"pending","event":"evt-7","intent":{"objective":"watch","workspace":"/tmp","owner_turn":"turn-1"}}`), 0o600))
	environment := &jobEnvironment{}
	jobs := openTestJobs(t, state, environment)
	got, err := jobs.Start("session", "pending", "ok", 1000, nil)
	if err != nil || got.Status != protocol.JobInterrupted || got.Sequence != 129 || environment.started.Load() != 0 {
		t.Fatal(got, err)
	}
	_, err = jobs.Start("session", "next", "ok", 1000, nil)
	must(t, err)
	if got := settle(t, jobs, "next"); got.Sequence != 130 {
		t.Fatal(got)
	}

	// An active job is never evicted.
	state = t.TempDir()
	jobs = openTestJobs(t, state, environment)
	_, err = jobs.Start("session", "long", "wait", 60_000, nil)
	must(t, err)
	run := func(id string) error {
		_, err := jobs.Start("session", id, "ok", 1000, nil)
		if err == nil {
			settle(t, jobs, id)
		}
		return err
	}
	for index := range maxJobRecords - 1 {
		must(t, run(fmt.Sprintf("job-%d", index)))
	}
	refused(t, run("more"), "history limit")
	_, err = jobs.ClaimCompletions("session")
	must(t, err)
	must(t, run("more"))
	if _, err := jobs.Output("session", "job-0"); err == nil {
		t.Fatal("oldest record kept")
	}
	if got, err := jobs.Status("session", "long"); err != nil || got.Status != protocol.JobRunning {
		t.Fatal(got, err)
	}
	if _, err := jobs.Output("session", "job-1"); err != nil {
		t.Fatal(err)
	}
	must(t, jobs.Shutdown())

	// Too many records: announced ones go, unannounced ones stop the open.
	directory := filepath.Join(state, "jobs", "session")
	count := func() int {
		found, err := filepath.Glob(filepath.Join(directory, "*.json"))
		must(t, err)
		return len(found)
	}
	_, err = os.Stat(filepath.Join(directory, "lock"))
	must(t, err)
	savedRecord(t, state, "session", "extra-0", now, 1000)
	savedRecord(t, state, "session", "extra-1", now, 1001)
	jobs = openTestJobs(t, state, environment)
	if count() != maxJobRecords {
		t.Fatal(count())
	}
	must(t, jobs.Shutdown())
	state = t.TempDir()
	for index := range maxJobRecords + 1 {
		savedRecord(t, state, "session", fmt.Sprintf("job-%d", index), now, uint64(index+1))
	}
	for _, path := range must1(filepath.Glob(filepath.Join(state, "jobs", "session", "*.json"))) {
		data := strings.Replace(string(must1(os.ReadFile(path))), `"error":null`, `"error":null,"delivery":"pending","event":"e"`, 1)
		must(t, os.WriteFile(path, []byte(data), 0o600))
	}
	directory = filepath.Join(state, "jobs", "session")
	_, err = OpenJobs(state, "session", environment)
	refused(t, err, "job count exceeds")
	if count() != maxJobRecords+1 {
		t.Fatal("records were deleted", count())
	}
}

func must1[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

func TestJobLiveOutputSwitchAndStorageFailure(t *testing.T) {
	jobs, workspace, state := shellJobs(t)
	release := func() { must(t, os.WriteFile(filepath.Join(workspace, "release"), nil, 0o600)) }
	const wait = "while [ ! -e release ]; do sleep .01; done; "
	_, err := jobs.Start("session", "live", "echo first; "+wait+"echo last", 10_000, nil)
	must(t, err)
	if !eventually(func() bool {
		saved, err := SavedJobOutput(state, "session", "live")
		text := string(mustJSON(saved.Output))
		return err == nil && saved.Job.Status == protocol.JobRunning && strings.Contains(text, "first") && !strings.Contains(text, "last")
	}) {
		t.Fatal("no live output")
	}
	cancelled, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := jobs.Wait(cancelled, "session", "live", 3000); err == nil {
		t.Fatal("cancelled wait succeeded")
	}
	if got, err := jobs.Status("session", "live"); err != nil || got.Status != protocol.JobRunning {
		t.Fatal(got, err)
	}
	release()
	settle(t, jobs, "live")
	saved, err := SavedJobOutput(state, "session", "live")
	must(t, err)
	if _, err := os.Stat(filepath.Join(state, "jobs", "session", "live", "live.stdout")); err == nil || !strings.Contains(string(mustJSON(saved.Output)), "last") {
		t.Fatal("live file kept", saved)
	}
	must(t, os.Remove(filepath.Join(workspace, "release")))

	_, err = jobs.Start("session", "switched", wait+"touch late", 20_000, nil)
	must(t, err)
	must(t, jobs.Select("new"))
	if _, err := jobs.Output("session", "switched"); err == nil {
		t.Fatal("old session readable")
	}
	if list, err := jobs.List("new"); err != nil || len(list) != 0 {
		t.Fatal(list, err)
	}
	must(t, jobs.Select("session"))
	for _, call := range []func(string, string) (protocol.JobSummary, error){jobs.Status, jobs.Cancel} {
		if got, err := call("session", "switched"); err != nil || got.Status != protocol.JobCancelled {
			t.Fatal(got, err)
		}
	}

	// Keep the fault-injected store separate from the healthy fixture. Its
	// shutdown must report the same storage error, not silently discard it.
	must(t, jobs.Shutdown())
	failedJobs, err := OpenJobs(state, "session", jobs.environment)
	must(t, err)
	var storageErr error
	t.Cleanup(func() {
		if err := failedJobs.Shutdown(); !errors.Is(err, storageErr) {
			t.Errorf("shutdown error = %v, want storage failure %v", err, storageErr)
		}
	})
	_, err = failedJobs.Start("session", "check", wait+"printf done", 5000, nil)
	must(t, err)
	directory, hidden := filepath.Join(state, "jobs", "session"), filepath.Join(state, "jobs", "hidden")
	must(t, os.Rename(directory, hidden))
	release()
	_, storageErr = failedJobs.Wait(t.Context(), "session", "check", 5000)
	if storageErr == nil || !errors.Is(storageErr, os.ErrNotExist) || !strings.Contains(storageErr.Error(), "job outcome could not be saved") {
		t.Fatal("unsaved outcome did not report the storage failure", storageErr)
	}
	if _, err := failedJobs.List("session"); err == nil {
		t.Fatal("poisoned store listed")
	}
	if _, err := failedJobs.Start("session", "another", "true", 1000, nil); err == nil {
		t.Fatal("poisoned store started a job")
	}
	record := string(must1(os.ReadFile(filepath.Join(hidden, "check.json"))))
	if !strings.Contains(record, `"running"`) {
		t.Fatal(record)
	}
}

func TestServicesRunWithoutDeadlineAndToolControlsThem(t *testing.T) {
	jobs, _, _ := shellJobs(t)
	service, err := jobs.StartService("session", "db", "printf ready; sleep 30")
	if err != nil || service.Kind != protocol.KindService || service.Status != protocol.JobRunning {
		t.Fatal(service, err)
	}
	if probe, _ := runJob(t, jobs, "probe", "sleep 5", 200); probe.ExitCode == nil || *probe.ExitCode != 124 {
		t.Fatal(probe)
	}
	if again, err := jobs.StartService("session", "db", "printf ready; sleep 30"); err != nil || again.ID != "db" || again.Status != protocol.JobRunning {
		t.Fatal(again, err)
	}
	_, err = jobs.StartService("session", "once", "printf done")
	must(t, err)
	if got := settle(t, jobs, "once"); got.Status != protocol.JobSucceeded || got.ExitCode == nil || *got.ExitCode != 0 {
		t.Fatal(got)
	}
	for _, denied := range []policy.ToolPolicy{policy.NewToolPolicy(policy.ModePlan, "service", "bash"),
		policy.NewToolPolicy(policy.ModeExec, "jobs", "bash"), policy.NewToolPolicy(policy.ModeExec, "service")} {
		_, err := NewServiceTool(jobs, denied).Execute(t.Context(), jsontext.Value(`{"action":"start","id":"denied","command":"sleep 5"}`), nil)
		if !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(err)
		}
	}
	if _, err := jobs.Status("session", "denied"); err == nil {
		t.Fatal("denied service exists")
	}
	tool := NewServiceTool(jobs, policy.NewToolPolicy(policy.ModeExec, "service", "bash"))
	run := func(args string) (string, error) { return tool.Execute(t.Context(), jsontext.Value(args), nil) }
	_, err = run(`{"action":"start","id":"timed","command":"sleep 5","timeout_ms":1}`)
	refused(t, err, "unknown field")
	list, err := run(`{"action":"list"}`)
	if err != nil || !strings.Contains(list, `"db"`) || strings.Contains(list, `"probe"`) {
		t.Fatal(list, err)
	}
	_, err = run(`{"action":"stop","id":"probe"}`)
	refused(t, err, "is a job, not a service")
	_, err = run(`{"action":"stop","id":"db"}`)
	must(t, err)
	if got := settle(t, jobs, "db"); got.Status != protocol.JobCancelled {
		t.Fatal(got)
	}
	if result, err := jobs.Output("session", "db"); err != nil || !strings.Contains(result.Output.Stdout, "ready") {
		t.Fatal(result, err)
	}
	if stopped, err := jobs.StopAllServices(); err != nil || len(stopped) != 0 {
		t.Fatal(stopped, err)
	}
}

func TestJobStopGraceAndClosedPort(t *testing.T) {
	jobs, workspace, _ := shellJobs(t)
	marker := func() string {
		data, _ := os.ReadFile(filepath.Join(workspace, "marker"))
		return string(data)
	}
	got, _ := runJob(t, jobs, "deadline", "trap 'printf done >marker; exit 0' TERM; while :; do sleep 0.05; done", 300)
	if got.ExitCode == nil || *got.ExitCode != 124 || marker() != "done" {
		t.Fatal(got, marker())
	}
	_, err := jobs.Start("session", "stubborn", "trap '' TERM; echo >ready; while :; do sleep 0.05; done", 60_000, nil)
	must(t, err)
	if !eventually(func() bool { _, err := os.Stat(filepath.Join(workspace, "ready")); return err == nil }) {
		t.Fatal("not ready")
	}
	began := time.Now()
	_, err = jobs.Cancel("session", "stubborn")
	must(t, err)
	if got := settle(t, jobs, "stubborn"); got.Status != protocol.JobCancelled || time.Since(began) < 4*time.Second {
		t.Fatal(got, time.Since(began))
	}

	listener, err := net.Listen("tcp", "127.0.0.1:0")
	must(t, err)
	port := listener.Addr().(*net.TCPAddr).Port
	must(t, listener.Close())
	_, err = jobs.Start("session", "closed", fmt.Sprintf(`python3 -c 'import socket,time
s=socket.socket(); s.bind(("127.0.0.1",%d)); s.close(); open("closed","w").close(); time.sleep(60)'`, port), 60_000, nil)
	must(t, err)
	if !eventually(func() bool { _, err := os.Stat(filepath.Join(workspace, "closed")); return err == nil }) {
		t.Fatal("not ready")
	}
	_, err = jobs.Cancel("session", "closed")
	must(t, err)
	settle(t, jobs, "closed")
	result, err := jobs.Output("session", "closed")
	if err != nil || result.Error != nil && strings.Contains(*result.Error, "service start") {
		t.Fatal(result, err)
	}
}

func TestJobDependenciesFollowTheProvider(t *testing.T) {
	jobs, workspace, _ := shellJobs(t)
	start := func(id, command string, dependsOn ...string) {
		t.Helper()
		_, err := jobs.Start("session", id, command, 10_000, dependsOn)
		must(t, err)
	}
	gate := func(name string) string { return "while [ ! -e " + name + " ]; do sleep .01; done" }
	open := func(name string) { must(t, os.WriteFile(filepath.Join(workspace, name), nil, 0o600)) }

	start("db", gate("good"))
	start("app", gate("finish"), "db")
	open("good")
	if got := settle(t, jobs, "db"); got.Status != protocol.JobSucceeded {
		t.Fatal(got)
	}
	if got, err := jobs.Status("session", "app"); err != nil || got.Status != protocol.JobRunning {
		t.Fatal(got, err)
	}
	open("finish")
	if got := settle(t, jobs, "app"); got.Status != protocol.JobSucceeded {
		t.Fatal(got)
	}

	start("redis", gate("fail")+"; exit 1")
	start("early", "true", "redis")
	settle(t, jobs, "early")
	start("one", "sleep 30", "redis")
	start("two", "sleep 30", "redis")
	open("fail")
	if got := settle(t, jobs, "redis"); got.Status != protocol.JobFailed {
		t.Fatal(got)
	}
	one, two := settle(t, jobs, "one"), settle(t, jobs, "two")
	if one.Status != protocol.JobBlocked || two.Status != protocol.JobBlocked || one.Sequence == two.Sequence {
		t.Fatal(one, two)
	}
	for id, sequence := range map[string]uint64{"one": one.Sequence, "two": two.Sequence} {
		if got, err := jobs.Status("session", id); err != nil || got.Sequence != sequence {
			t.Fatal(got, err)
		}
	}
	if got, err := jobs.Status("session", "early"); err != nil || got.Status != protocol.JobSucceeded {
		t.Fatal(got, err)
	}
	if result, err := jobs.Output("session", "one"); err != nil || result.Error == nil || !strings.Contains(*result.Error, "redis") {
		t.Fatal(result, err)
	}
}

func TestJobRunningServiceOfADeadServerIsInterruptedOnce(t *testing.T) {
	state := t.TempDir()
	root := filepath.Join(state, "jobs", "session")
	must(t, os.MkdirAll(filepath.Join(root, "live"), 0o700))
	child := exec.Command("sleep", "300")
	child.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	must(t, child.Start())
	done := make(chan struct{})
	go func() {
		// Discarded on purpose: the test stops the child with a signal.
		_ = child.Wait()
		close(done)
	}()
	t.Cleanup(func() { testutil.Call(t, child.Process.Kill) })
	must(t, os.WriteFile(filepath.Join(root, "live", "web.pid"), fmt.Appendf(nil, "%d", child.Process.Pid), 0o600))
	must(t, os.WriteFile(filepath.Join(root, "web.json"), []byte(
		`{"session_id":"session","id":"web","kind":"service","command":"sleep 300","timeout_ms":0,"status":"running","sequence":0,"output":null,"error":null}`), 0o600))
	for range 2 {
		jobs, err := OpenJobs(state, "session", &jobEnvironment{})
		must(t, err)
		got, err := jobs.Status("session", "web")
		if err != nil || got.Status != protocol.JobInterrupted || got.Sequence != 1 {
			t.Fatal(got, err)
		}
		must(t, jobs.Shutdown())
	}
	select {
	case <-done:
	case <-time.After(6 * time.Second):
		t.Fatal("the recorded group still runs")
	}
}
