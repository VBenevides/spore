package server

import (
	"context"
	"encoding/json/v2"
	"fmt"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

type resumeJobEnvironment struct {
	sandbox.FakeEnvironment
	started atomic.Int32
}

func (e *resumeJobEnvironment) Execute(context.Context, sandbox.Operation) (sandbox.Output, error) {
	e.started.Add(1)
	return sandbox.Output{ExitCode: 2}, nil
}

type resumeJobsApplication struct {
	Application
	jobs *harness.Jobs
}

func (a resumeJobsApplication) Jobs() *harness.Jobs { return a.jobs }

func resumeTestServer(t *testing.T) (*Server, *harness.Application) {
	t.Helper()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = t.TempDir(), filepath.Join(t.TempDir(), "state"), "none"
	config.Tools = []string{"read", "bash", "jobs"}
	app, err := harness.OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	server := NewServer(app)
	server.out = make(chan outFrame, 256)
	t.Cleanup(func() {
		server.unwatch()
		server.lookups.Wait()
		if err := app.Close(); err != nil {
			t.Error(err)
		}
	})
	return server, app
}

func resumeHandle(t *testing.T, server *Server, id string, command protocol.Command) {
	t.Helper()
	var events chan agent.Event
	var finished chan promptDone
	if _, err := server.handle(context.Background(), id, command, &events, &finished); err != nil {
		t.Fatal(err)
	}
}

func resumeUpdate(t *testing.T, updates <-chan jobUpdate) jobUpdate {
	t.Helper()
	select {
	case update := <-updates:
		return update
	case <-time.After(10 * time.Second):
		t.Fatal("job notification worker did not finish")
		return jobUpdate{}
	}
}

func resumeFrames(t *testing.T, server *Server) []map[string]any {
	t.Helper()
	var frames []map[string]any
	for len(server.out) > 0 {
		var frame map[string]any
		if err := json.Unmarshal((<-server.out).data, &frame); err != nil {
			t.Fatal(err)
		}
		frames = append(frames, frame)
	}
	return frames
}

func TestResumeBacklogResponsiveness(t *testing.T) {
	server, _ := resumeTestServer(t)
	resumeHandle(t, server, "init", protocol.InitializeCommand{Version: protocol.Version})
	if err := server.finishJobs(resumeUpdate(t, server.watched.jobUpdate)); err != nil {
		t.Fatal(err)
	}
	resumeFrames(t, server)
	started, release := make(chan struct{}), make(chan struct{})
	server.startJobUpdate(func() jobUpdate {
		close(started)
		<-release
		return jobUpdate{session: server.app.SessionID(), saved: true}
	})
	// Always release a blocked worker before the server cleanup waits for it.
	defer close(release)
	<-started
	pending := server.watched.jobUpdate
	resumeHandle(t, server, "state", protocol.StateCommand{})
	resumeHandle(t, server, "cancel", protocol.CancelCommand{})
	frames := resumeFrames(t, server)
	if len(frames) != 2 || frames[0]["id"] != "state" || frames[1]["id"] != "cancel" {
		t.Fatalf("requests waited behind notification work: %v", frames)
	}
	select {
	case <-pending:
		t.Fatal("notification worker finished before it was released")
	default:
	}
	// Repeated live updates must not start unbounded parallel workers.
	for range 32 {
		if err := server.emitJobs(true); err != nil {
			t.Fatal(err)
		}
	}
	if server.watched.jobUpdate != pending || !server.watched.jobsDirty {
		t.Fatal("job updates did not coalesce")
	}
}

func TestResumeCompletionSummary(t *testing.T) {
	server, app := resumeTestServer(t)
	state, session := t.TempDir(), app.SessionID()
	environment := &resumeJobEnvironment{}
	jobs, err := harness.OpenJobs(state, session, environment)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		server.lookups.Wait()
		if err := jobs.Shutdown(); err != nil {
			t.Error(err)
		}
	})
	const count = 32
	for i := range count {
		id := fmt.Sprintf("saved-%02d", i)
		if _, err := jobs.Start(session, id, "fixture-only", 1000, nil); err != nil {
			t.Fatal(err)
		}
		if summary, err := jobs.Wait(context.Background(), session, id, 10000); err != nil || summary.Status != protocol.JobFailed {
			t.Fatal(summary, err)
		}
	}
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	jobs, err = harness.OpenJobs(state, session, environment)
	if err != nil {
		t.Fatal(err)
	}
	server.app = resumeJobsApplication{Application: app, jobs: jobs}
	resumeHandle(t, server, "init", protocol.InitializeCommand{Version: protocol.Version})
	resumeHandle(t, server, "next", protocol.StateCommand{})
	// Without draining the worker, initialization and the next request have
	// already replied. Completion persistence cannot delay either handler.
	frames := resumeFrames(t, server)
	if frames[0]["id"] != "init" || frames[len(frames)-1]["id"] != "next" {
		t.Fatalf("unexpected reply ordering: %v", frames)
	}
	update := resumeUpdate(t, server.watched.jobUpdate)
	if update.err != nil || len(update.claimed) != count || len(update.listed) != count {
		t.Fatalf("saved outcomes: %+v", update)
	}
	if err := server.finishJobs(update); err != nil {
		t.Fatal(err)
	}
	notices, states := 0, 0
	for _, frame := range resumeFrames(t, server) {
		params := frame["params"].(map[string]any)
		switch params["event"] {
		case "job_completed":
			t.Fatal("saved outcome emitted an individual failure notice")
		case "notice":
			notices++
			message := params["data"].(map[string]any)["message"].(string)
			if !strings.Contains(message, "Saved job outcomes: 32") || !strings.Contains(message, "/jobs") {
				t.Fatal(message)
			}
		case "jobs_state":
			states++
			if len(params["data"].(map[string]any)["jobs"].([]any)) != count {
				t.Fatal("individual outcomes were lost")
			}
		}
	}
	if notices != 1 || states != 1 || environment.started.Load() != count {
		t.Fatal("notice flood, lost state, or replay", notices, states, environment.started.Load())
	}
	// Acknowledgements must survive another reopen, not just this process's cache.
	if err := jobs.Shutdown(); err != nil {
		t.Fatal(err)
	}
	jobs, err = harness.OpenJobs(state, session, environment)
	if err != nil {
		t.Fatal(err)
	}
	if again, err := jobs.ClaimCompletions(session); err != nil || len(again) != 0 {
		t.Fatal("saved notices repeated", again, err)
	}
}

func TestResumeDropsPreviousWatchResults(t *testing.T) {
	server, _ := resumeTestServer(t)
	started, release := make(chan struct{}), make(chan struct{})
	session := server.app.SessionID()
	server.startJobUpdate(func() jobUpdate {
		close(started)
		<-release
		return jobUpdate{session: session, saved: true, claimed: []protocol.JobSummary{{ID: "old"}}}
	})
	defer close(release)
	<-started
	old := server.watched.jobUpdate
	// Also cover returning to the same session ID: identity alone is not enough.
	if err := server.emitStores(); err != nil {
		t.Fatal(err)
	}
	if server.watched.jobUpdate == old {
		t.Fatal("session switch retained the previous notification channel")
	}
	if err := server.finishJobs(resumeUpdate(t, server.watched.jobUpdate)); err != nil {
		t.Fatal(err)
	}
	for _, frame := range resumeFrames(t, server) {
		params, _ := frame["params"].(map[string]any)
		if params["event"] == "notice" || params["event"] == "job_completed" {
			t.Fatal("previous session notification leaked", params)
		}
	}
}
