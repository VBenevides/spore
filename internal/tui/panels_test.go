package tui

import (
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const jobList = `"result":{"jobs":[
 {"session_id":"s1","id":"j1","status":"running","command":"make test","started_at":10,"finished_at":0},
 {"session_id":"s1","id":"j2","status":"failed","exit_code":2,"command":"lint","started_at":20,"finished_at":25},
 {"session_id":"other","id":"j3","status":"succeeded","command":"elsewhere","started_at":30,"finished_at":31},
 {"session_id":"s1","id":"v1","kind":"service","status":"running","command":"serve","started_at":5,"finished_at":0}]}`

func (a *app) receive(t *testing.T, frame string) {
	t.Helper()
	if err := a.server(ServerMessage{Frame: []byte(frame)}); err != nil {
		t.Fatal(err)
	}
}

func TestJobsPanelFiltersOrdersAndCancels(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/jobs")
	a.respond(t, sender, jobList)
	screen := a.text()
	if !strings.Contains(screen, "Current Session (2)") || !strings.Contains(screen, "All Sessions (3)") ||
		strings.Contains(screen, "elsewhere") || strings.Contains(screen, "serve") {
		t.Fatal(screen)
	}
	// The newest job comes first. A finished job cannot be cancelled.
	a.typeText("d")
	if len(sender.commands) != 1 || !strings.Contains(screen, "exit 2") {
		t.Fatal(sender.commands, screen)
	}
	a.press(tcell.KeyDown, 0)
	a.typeText("d")
	if sender.last() != (protocol.JobCancelCommand{Session: "s1", ID: "j1"}) {
		t.Fatal(sender.commands)
	}
	a.receive(t, `{"method":"event","params":{"sequence":1,"turn_id":null,"event":"job_completed","data":{"job":{"session_id":"s1","id":"j1","status":"cancelled","sequence":1,"exit_code":null,"truncated":false,"cancellation_pending":false}}}}`)
	if row, _ := a.ops.selectedRow(); row.id != "j1" || row.status != "cancelled" || row.finished == 0 {
		t.Fatal(row)
	}
	a.press(tcell.KeyTab, 0)
	if !strings.Contains(a.text(), "elsewhere") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEsc, 0)
	if a.ops != nil {
		t.Fatal("panel stayed open")
	}
	a.enter("/services")
	a.respond(t, sender, jobList)
	if screen := a.text(); !strings.Contains(screen, "serve · service") || strings.Contains(screen, "make test") {
		t.Fatal(screen)
	}
}

func TestJobOutputRefreshesAndReturns(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/jobs")
	a.respond(t, sender, jobList)
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.JobOutputCommand{Session: "s1", ID: "j1"}) {
		t.Fatal(sender.commands)
	}
	running := `"result":{"job":{"status":"running"},"output":{"stdout":"","stderr":""}}`
	a.respond(t, sender, running)
	if screen := a.text(); !strings.Contains(screen, "Running. No output yet.") || !a.detail.follow {
		t.Fatal(screen)
	}
	before := len(sender.commands)
	a.refreshDetail(time.Now())
	if len(sender.commands) != before {
		t.Fatal("refreshed too early")
	}
	a.refreshDetail(time.Now().Add(2 * time.Second))
	a.respond(t, sender, `"result":{"job":{"status":"failed","finished_at":40},"output":{"stdout":"`+strings.Repeat(`line\n`, 60)+`","stderr":"boom"}}`)
	if a.detail.follow || !a.detail.refresh.IsZero() {
		t.Fatal("a finished job still follows")
	}
	a.draw()
	a.press(tcell.KeyEnd, 0)
	if screen := a.text(); !strings.Contains(screen, "boom") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEsc, 0)
	if a.detail != nil || a.ops == nil || a.ops.selected != 1 {
		t.Fatal("did not return to the list")
	}
}

func TestAgentPanelOpensDetailAndFollowsState(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/agents")
	a.respond(t, sender, `"result":{"agents":[{"session_id":"s1","id":"a1","task":"scan","status":"running","started_at":1,"finished_at":0,"output":"","output_truncated":false,"error":null}]}`)
	a.press(tcell.KeyEnter, 0)
	a.respond(t, sender, `"result":{"agent":{"session_id":"s1","id":"a1","task":"scan","status":"completed","started_at":1,"finished_at":9,"output":"found it","output_truncated":false,"error":null},"transcript":[{"role":"assistant","text":"looking","tool":null,"is_error":false}]}`)
	screen := a.text()
	for _, want := range []string{"[SUB-AGENT] a1 · completed · 8s", "found it", "Transcript", "looking"} {
		if !strings.Contains(screen, want) {
			t.Fatal(screen)
		}
	}
}

func TestTaskBoardOpensAndCloses(t *testing.T) {
	a, _ := readyApp(t)
	a.press(tcell.KeyCtrlT, tcell.ModCtrl)
	if a.tasksOpen() || !strings.Contains(a.text(), "No task board") {
		t.Fatal(a.text())
	}
	evidence := "go test"
	a.state.Tasks = &protocol.TaskBoard{Revision: 3, Phases: []protocol.TaskPhase{{Name: "Build", Tasks: []protocol.Task{{Title: "port", Status: protocol.TaskActive, Evidence: &evidence}}}}}
	a.press(tcell.KeyCtrlT, tcell.ModCtrl)
	screen := a.text()
	for _, want := range []string{"Build", "[>] port", "go test", "Revision 3"} {
		if !strings.Contains(screen, want) {
			t.Fatal(screen)
		}
	}
	a.typeText("x")
	a.press(tcell.KeyCtrlT, tcell.ModCtrl)
	if a.tasksOpen() || a.editor.Text() != "" {
		t.Fatal("tasks did not own the keys")
	}
}
