package harness

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestTerminalControlLine(t *testing.T) {
	for text, want := range map[string]string{
		"work\nGOAL_COMPLETE: x\n\n":      "GOAL_COMPLETE: x",
		"GOAL_COMPLETE: x\nmore":          "more",
		"```\nGOAL_COMPLETE: x\n```":      "",
		"~~~~\n~~~\nGOAL_COMPLETE: x":     "",
		"```\na\n```\n  GOAL_BLOCKED: y ": "GOAL_BLOCKED: y",
	} {
		if got := terminalControlLine(text); got != want {
			t.Errorf("%q: %q", text, got)
		}
	}
}

func TestFollowGoal(t *testing.T) {
	state := t.TempDir()
	goals, err := SessionGoals(state, "s")
	if err != nil {
		t.Fatal(err)
	}
	follow := func(text, status string) (GoalStep, GoalStatus) {
		t.Helper()
		if _, err := goals.Replace("ship", DefaultGoalBudget(), nil); err != nil {
			t.Fatal(err)
		}
		step := FollowGoal(state, "s", text, status, 1)
		goal, err := goals.Load()
		if err != nil {
			t.Fatal(err)
		}
		return step, goal.Status
	}
	for _, test := range []struct {
		text, status, notice string
		want                 GoalStatus
	}{
		{"more to do", "completed", "", GoalActive},
		{"GOAL_COMPLETE: done", "completed", "Goal complete: done", GoalCompleted},
		{"GOAL_BLOCKED: no key", "completed", "Goal blocked: no key", GoalStopped},
		{"GOAL_PAUSED: asked", "completed", "Goal paused after a user-requested pause: asked turn; /goal resume continues it.", GoalPaused},
		{"", "cancelled", "Goal paused after a cancelled turn; /goal resume continues it.", GoalPaused},
	} {
		step, status := follow(test.text, test.status)
		if step.Notice != test.notice || status != test.want || (test.notice == "") != strings.Contains(step.Prompt, "Objective: ship") {
			t.Errorf("%q: %+v %s", test.text, step, status)
		}
	}
	if _, err := goals.Replace("ship", DefaultGoalBudget(), nil); err != nil {
		t.Fatal(err)
	}
	if ReportedGoal(state, "s", "GOAL_COMPLETE:") != "" || ReportedGoal(state, "s", "plain") != "" {
		t.Fatal("an unmarked turn settled the goal")
	}
	prompt := IdleGoalPrompt(state, "s")
	for _, requirement := range []string{
		"Objective: ship",
		"Context-window pressure, a large scope, and unfinished coverage are not blockers",
		"durable checkpoint",
		"host compacts context automatically",
		"No model-callable compaction tool is required",
		"Resume from the checkpoint after compaction",
		"cumulative goal token budget",
		"actual compaction failure with its observed error",
		"A blocked subtask does not block independent work",
		"Record its blocker and continue other authorized steps",
		"only when no further authorized progress is possible",
		"emit neither marker",
	} {
		if !strings.Contains(prompt, requirement) {
			t.Fatal("goal controller misses", requirement)
		}
	}
	if got := ReportedGoal(state, "s", "GOAL_COMPLETE: ok"); got != "Goal complete: ok" || IdleGoalPrompt(state, "s") != "" {
		t.Fatal(got)
	}
}

func TestWithdrawLastPrompt(t *testing.T) {
	root := t.TempDir()
	script := filepath.Join(root, "script.json")
	if err := os.WriteFile(script, []byte("[]"), 0o600); err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace, config.StateDir = root, filepath.Join(root, "state")
	config.Backend, config.Script = "none", &script
	app, err := OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, app)
	add := func(role string) {
		t.Helper()
		if err := app.session.Append(mustJSON(map[string]any{"type": "message", "message": map[string]any{"role": role, "text": "hello", "tool_call_id": nil, "tool_calls": []any{}, "is_error": false}})); err != nil {
			t.Fatal(err)
		}
		if app.history, err = app.session.History(); err != nil {
			t.Fatal(err)
		}
	}
	add("user")
	add("assistant")
	if id, err := app.WithdrawLastPrompt(); id != 0 || err != nil {
		t.Fatal("an answered prompt was withdrawn", id, err)
	}
	add("user")
	before := len(app.history)
	if id, err := app.WithdrawLastPrompt(); id == 0 || err != nil {
		t.Fatal(id, err)
	}
	if len(app.history) != before-1 {
		t.Fatal(app.history)
	}
}
