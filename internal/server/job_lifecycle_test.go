package server

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

type jobServer struct {
	t       *testing.T
	server  *Server
	input   io.Writer
	output  *bufio.Reader
	session string
	events  []string
	sent    int
}

func newJobServer(t *testing.T, script string) *jobServer {
	t.Helper()
	server, input, output, _ := startTestServer(t, script)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	return &jobServer{t: t, server: server, input: input, output: output, session: server.app.SessionID()}
}

func (s *jobServer) next() map[string]any {
	s.t.Helper()
	frame := readTestFrame(s.t, s.output)
	if params, _ := frame["params"].(map[string]any); params != nil {
		s.events = append(s.events, params["event"].(string))
	}
	return frame
}

// send returns the reply and records the events read before it.
func (s *jobServer) send(id string, command protocol.Command) map[string]any {
	s.t.Helper()
	s.sent++
	id = fmt.Sprint(id, "-", s.sent)
	sendTestRequest(s.t, s.input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	for {
		if frame := s.next(); frame["id"] == id {
			return result(s.t, frame)
		}
	}
}

func (s *jobServer) until(event string) {
	s.t.Helper()
	for !slices.Contains(s.events, event) {
		s.next()
	}
}

func (s *jobServer) count(event string) int {
	n := 0
	for _, name := range s.events {
		if name == event {
			n++
		}
	}
	return n
}

func (s *jobServer) statuses(id string) []string {
	s.t.Helper()
	listed := s.send(id, protocol.JobsCommand{Session: s.session})
	var statuses []string
	jobs, _ := listed["jobs"].([]any)
	for _, job := range jobs {
		statuses = append(statuses, job.(map[string]any)["status"].(string))
	}
	return statuses
}

func (s *jobServer) waitFor(statuses ...string) {
	s.t.Helper()
	var got []string
	for n := range 200 {
		if got = s.statuses(fmt.Sprint("wait", n)); slices.Equal(got, statuses) {
			return
		}
		time.Sleep(50 * time.Millisecond)
	}
	s.t.Fatal("jobs did not reach", statuses, got)
}

// quiet checks that no further turn starts. A state reply follows any turn that
// the server started on its own.
func (s *jobServer) quiet(turns int) {
	s.t.Helper()
	time.Sleep(300 * time.Millisecond)
	s.send("quiet", protocol.StateCommand{})
	if got := s.count("turn_started"); got != turns {
		s.t.Fatal("turns started:", got, s.events)
	}
}

func jobStep(tool, id, command string, timeout int) string {
	limit := ""
	if timeout > 0 {
		limit = fmt.Sprintf(`,"timeout_ms":%d`, timeout)
	}
	return fmt.Sprintf(`{"reply":{"tool_calls":[{"id":%q,"name":%q,"arguments":{"action":"start","id":%q,"command":%q%s}}]}}`,
		id, tool, id, command, limit)
}

func TestFinishedJobStartsNoTurn(t *testing.T) {
	s := newJobServer(t, `[`+jobStep("jobs", "build", "true", 5000)+`,{"reply":{"text":"the build passed"}}]`)
	s.send("1", protocol.PromptCommand{Text: "run the build"})
	s.until("turn_finished")
	s.quiet(1)
	s.waitFor("succeeded")
}

func TestCancelledJobStartsNoTurn(t *testing.T) {
	s := newJobServer(t, `[`+jobStep("jobs", "slow", "sleep 30", 60000)+`,{"reply":{"text":"the run stopped"}}]`)
	s.send("1", protocol.PromptCommand{Text: "run the long check"})
	s.waitFor("running")
	s.send("cancel", protocol.JobCancelCommand{Session: s.session, ID: "slow"})
	s.until("turn_finished")
	s.quiet(1)
	s.waitFor("cancelled")
}

func TestLiveServiceDoesNotHoldTheTurn(t *testing.T) {
	s := newJobServer(t, `[`+jobStep("service", "db", "sleep 30", 0)+`,{"reply":{"text":"the service is up"}}]`)
	started := time.Now()
	s.send("1", protocol.PromptCommand{Text: "start the database"})
	s.until("turn_finished")
	if time.Since(started) > 10*time.Second {
		t.Fatal("a live service held the turn")
	}
	s.quiet(1)
}

// stubbornJobs starts processes that ignore SIGTERM. All but the last are
// services. The last is a job, which holds the turn.
func stubbornJobs(t *testing.T, ids ...string) *jobServer {
	t.Helper()
	script := `[`
	for n, id := range ids {
		tool, timeout := "service", 0
		if n+1 == len(ids) {
			tool, timeout = "jobs", 60000
		}
		script += jobStep(tool, id, "trap '' TERM; sleep 30", timeout) + ","
	}
	s := newJobServer(t, script+`{"reply":{"text":"the next answer"}}]`)
	s.send("1", protocol.PromptCommand{Text: "run the checks"})
	s.waitFor(slices.Repeat([]string{"running"}, len(ids))...)
	time.Sleep(300 * time.Millisecond) // each shell installs its trap
	return s
}

// cancelFast cancels the turn. The stop grace period is five seconds, so the
// reply must not wait for the processes.
func (s *jobServer) cancelFast() {
	s.t.Helper()
	started := time.Now()
	s.send("cancel", protocol.CancelCommand{})
	if elapsed := time.Since(started); elapsed > 2*time.Second {
		s.t.Fatal(elapsed)
	}
}

func TestCancelRepliesBeforeStubbornJobsEnd(t *testing.T) {
	s := stubbornJobs(t, "a-service", "one")
	s.cancelFast()
	s.until("turn_finished")
	s.events = nil
	s.send("again", protocol.PromptCommand{Text: "continue"})
	s.until("turn_finished")
	s.waitFor("cancelled", "cancelled")
	s.quiet(1)
}

func TestUnsavedJobRecordReachesTheClient(t *testing.T) {
	if os.Geteuid() == 0 {
		t.Skip("root writes into a read-only directory")
	}
	s := stubbornJobs(t, "one")
	directory := filepath.Join(s.server.app.Config().StateDir, "jobs", s.session)
	if err := os.Chmod(directory, 0o500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(directory, 0o700) })
	s.cancelFast()
	s.until("job_storage_error")
}
