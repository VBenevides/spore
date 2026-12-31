package server

import (
	"bufio"
	"io"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// goalServer serves a script with an active goal and no prompt sent yet.
func goalServer(t *testing.T, script string, budget harness.GoalBudget) (io.WriteCloser, *bufio.Reader, harness.Goals) {
	t.Helper()
	server, input, output, _ := startTestServer(t, script)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	goals, err := harness.SessionGoals(server.app.Config().StateDir, server.app.SessionID())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := goals.Start("finish the item", budget, nil); err != nil {
		t.Fatal(err)
	}
	return input, output, goals
}

type settled struct {
	started  int
	finished []map[string]any
	notices  []string
	pages    []map[string]any
}

// untilSettled reads until the given number of turns finished. The server
// starts a follow-up turn before it reads the next request, so the state reply
// shows that no further turn started.
func untilSettled(t *testing.T, input io.Writer, output *bufio.Reader, turns int) settled {
	t.Helper()
	var got settled
	sent := false
	for {
		if !sent && len(got.finished) >= turns {
			sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "settled", Command: protocol.StateCommand{}})
			sent = true
		}
		frame := readTestFrame(t, output)
		if frame["id"] == "settled" {
			return got
		}
		params, _ := frame["params"].(map[string]any)
		data, _ := params["data"].(map[string]any)
		switch params["event"] {
		case "turn_started":
			got.started++
		case "turn_finished":
			got.finished = append(got.finished, data)
		case "notice":
			got.notices = append(got.notices, data["message"].(string))
		case "page_state":
			got.pages = append(got.pages, data)
		}
	}
}

func goalState(t *testing.T, goals harness.Goals) harness.Goal {
	t.Helper()
	goal, err := goals.Load()
	if err != nil || goal == nil {
		t.Fatal(goal, err)
	}
	return *goal
}

func startGoalTurn(t *testing.T, script string, budget harness.GoalBudget, turns int) (settled, harness.Goals) {
	t.Helper()
	input, output, goals := goalServer(t, script, budget)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "1", Command: protocol.PromptCommand{Text: "start the goal"}})
	return untilSettled(t, input, output, turns), goals
}

func (s settled) hasNotice(prefix string) bool {
	return slices.ContainsFunc(s.notices, func(n string) bool { return strings.HasPrefix(n, prefix) })
}

func TestGoalContinuesAfterACheckpoint(t *testing.T) {
	got, goals := startGoalTurn(t, `[
		{"reply":{"text":"Context pressure: saved coverage and the next batch in a durable checkpoint."}},
		{"reply":{"text":"Resumed the checkpoint and finished.\nGOAL_COMPLETE: review report"}},
		{"reply":{"text":"This turn must never start."}}]`, harness.DefaultGoalBudget(), 2)
	goal := goalState(t, goals)
	if got.started != 2 || got.hasNotice("Goal blocked") || goal.Status != "completed" || goal.Turns != 1 ||
		!slices.Equal(goal.Outputs, []string{"review report"}) {
		t.Fatal(got, goal)
	}
	if len(got.pages) != 2 || got.pages[0]["total"] != float64(1) || got.pages[1]["total"] != float64(2) {
		t.Fatal(got.pages)
	}
	last := got.pages[1]["page"].(map[string]any)
	if last["index"] != float64(1) || last["detached"] != false || last["prompt_id"] == nil {
		t.Fatal(last)
	}
}

func TestGoalPausesOnRequestAndStopsOnBlock(t *testing.T) {
	got, goals := startGoalTurn(t, `[
		{"reply":{"text":"Here is the requested summary.\nGOAL_PAUSED: user requested a stop"}},
		{"reply":{"text":"This turn must never start."}}]`, harness.DefaultGoalBudget(), 1)
	if got.started != 1 || !got.hasNotice("Goal paused") || goalState(t, goals).Status != "paused" ||
		!strings.Contains(got.finished[0]["text"].(string), "requested summary") {
		t.Fatal(got)
	}
	if goal, err := goals.Resume(); err != nil || goal.Status != "active" {
		t.Fatal(goal, err)
	}

	got, goals = startGoalTurn(t, `[{"reply":{"text":"I cannot reach the provider.\nGOAL_BLOCKED: no credentials"}}]`,
		harness.DefaultGoalBudget(), 1)
	goal := goalState(t, goals)
	if got.started != 1 || !got.hasNotice("Goal blocked: no credentials") || goal.Status != "stopped" ||
		goal.StopReason == nil || *goal.StopReason != "no credentials" {
		t.Fatal(got, goal)
	}
}

func TestGoalStopsWhenItsTokenBudgetRunsOut(t *testing.T) {
	budget := harness.DefaultGoalBudget()
	budget.MaxTokens = 1
	got, goals := startGoalTurn(t, `[
		{"reply":{"text":"Part one.","usage":{"input_tokens":0,"output_tokens":1}}},
		{"reply":{"text":"This turn must never start."}}]`, budget, 1)
	goal := goalState(t, goals)
	if got.started != 1 || !got.hasNotice("Goal stopped:") || goal.Status != "stopped" || goal.Turns != 1 {
		t.Fatal(got, goal)
	}
}

func TestGoalResumeStartsATurn(t *testing.T) {
	for name, prepare := range map[string]func(harness.Goals) error{
		"paused": func(g harness.Goals) error { _, err := g.Pause(); return err },
		"stopped": func(g harness.Goals) error {
			if _, err := g.RecordTurn(120); err != nil {
				return err
			}
			_, err := g.Stop("credentials were unavailable")
			return err
		},
		"active": func(harness.Goals) error { return nil },
	} {
		t.Run(name, func(t *testing.T) {
			input, output, goals := goalServer(t, `[{"reply":{"text":"GOAL_COMPLETE: the item is finished"}}]`,
				harness.DefaultGoalBudget())
			if err := prepare(goals); err != nil {
				t.Fatal(err)
			}
			resumed := result(t, call(t, input, output, "resume", protocol.GoalResumeCommand{}))
			if resumed["status"] != "active" || resumed["stop_reason"] != nil {
				t.Fatal(resumed)
			}
			got := untilSettled(t, input, output, 1)
			if got.started != 1 || !got.hasNotice("Goal complete: the item is finished") ||
				goalState(t, goals).Status != "completed" {
				t.Fatal(got)
			}
			state := result(t, call(t, input, output, "state", protocol.StateCommand{}))
			messages, _ := state["messages"].([]any)
			if !slices.ContainsFunc(messages, func(m any) bool {
				message := m.(map[string]any)
				return message["role"] == "user" && message["text"] == "Continue your goal"
			}) {
				t.Fatal(state)
			}
			if call(t, input, output, "again", protocol.GoalResumeCommand{})["error"] == nil {
				t.Fatal("a completed goal resumed")
			}
			if got := untilSettled(t, input, output, 0); got.started != 0 {
				t.Fatal(got)
			}
		})
	}
}

// Clients send no prompt after these requests, so the server must start the turn.
func TestNewGoalStartsOneTurn(t *testing.T) {
	for _, command := range []protocol.Command{
		protocol.GoalSetCommand{Objective: "finish the item"}, protocol.GoalSelectCommand{Name: "solve"},
	} {
		input, output := startedServer(t, `[
			{"reply":{"text":"GOAL_COMPLETE: done"}},
			{"reply":{"text":"This turn must never start."}}]`)
		result(t, call(t, input, output, "new", command))
		if got := untilSettled(t, input, output, 1); got.started != 1 || !got.hasNotice("Goal complete: done") {
			t.Fatal(command.Method(), got)
		}
	}
}

func TestGoalResumeDuringATurnStartsNoSecondTurn(t *testing.T) {
	input, output, goals := goalServer(t, `[{"reply":{"text":"GOAL_COMPLETE: existing turn output"},"delay_ms":1000}]`,
		harness.DefaultGoalBudget())
	if _, err := goals.Pause(); err != nil {
		t.Fatal(err)
	}
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "finish the item"}))
	nextEvent(t, output, "turn_started")
	if resumed := result(t, call(t, input, output, "resume", protocol.GoalResumeCommand{})); resumed["status"] != "active" {
		t.Fatal(resumed)
	}
	got := untilSettled(t, input, output, 1)
	goal := goalState(t, goals)
	if got.started != 0 || len(got.finished) != 1 || !got.hasNotice("Goal resumed") || goal.Status != "completed" ||
		!slices.Equal(goal.Outputs, []string{"existing turn output"}) {
		t.Fatal(got, goal)
	}
}
