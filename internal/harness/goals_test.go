package harness

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"syscall"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func mustGoal(t *testing.T) func(Goal, error) Goal {
	return func(goal Goal, err error) Goal {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return goal
	}
}

func refused(t *testing.T, err error, part string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), part) {
		t.Fatalf("want %q, got %v", part, err)
	}
}

func TestGoalLifecycleNeedsOutputsAndBudgets(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	goals := NewGoals(state)
	if goal, err := goals.Load(); goal != nil || err != nil {
		t.Fatal(goal, err)
	}
	if _, err := os.Stat(state); err == nil {
		t.Fatal("load created state")
	}
	ok := mustGoal(t)
	first := ok(goals.Start("  work  ", GoalBudget{10, 1}, nil))
	if first.Objective != "work" || first.Status != GoalActive {
		t.Fatalf("%+v", first)
	}
	_, err := goals.Start("other", DefaultGoalBudget(), nil)
	refused(t, err, "already open")
	ok(goals.Pause())
	_, err = goals.RecordTurn(1)
	refused(t, err, "not active")
	ok(goals.Resume())
	for _, outputs := range [][]string{nil, {" "}, {"a\nb"}, {strings.Repeat("x", 513)}, make([]string, 33)} {
		if _, err := goals.Complete(outputs); err == nil {
			t.Fatal("bad outputs accepted")
		}
	}
	if goal := ok(goals.RecordTurn(10)); goal.Status != GoalStopped || *goal.StopReason != "token budget exhausted" {
		t.Fatalf("%+v", goal)
	}
	_, err = goals.Resume()
	refused(t, err, "token budget exhausted (10/10)")
	change, err := goals.Replace("next", GoalBudget{100, 1}, nil)
	if err != nil || change.PreviousGoal.ID != first.ID || change.Turns != 0 {
		t.Fatal(change, err)
	}
	ok(goals.RecordRetry())
	if goal := ok(goals.RecordRetry()); goal.Status != GoalStopped {
		t.Fatal("retry budget not enforced")
	}
	_, err = goals.Resume()
	refused(t, err, "retry budget exhausted (1/1)")
	digest := "one"
	ok2 := func(change GoalChange, err error) { t.Helper(); ok(change.Goal, err) }
	ok2(goals.Replace("tasks", DefaultGoalBudget(), &digest))
	ok(goals.CheckTasks("one"))
	ok(goals.CheckTasks("two"))
	_, err = goals.Resume()
	refused(t, err, "task list changed")
	ok2(goals.Replace("uncertain", DefaultGoalBudget(), nil))
	ok(goals.StopUncertain("maybe wrote"))
	_, err = goals.Resume()
	refused(t, err, "uncertain effect")
	_, err = goals.Stop("again")
	refused(t, err, "already finished")
	if err := goals.Clear(); err != nil {
		t.Fatal(err)
	}
	for _, objective := range []string{"", "   ", "\x01\x02", strings.Repeat("é", 2001)} {
		if _, err := goals.Start(objective, DefaultGoalBudget(), nil); err == nil {
			t.Fatal("bad objective accepted")
		}
	}
	for _, budget := range []GoalBudget{{0, 1}, {GoalMaxTokens + 1, 1}, {1, 4}} {
		if _, err := goals.Start("x", budget, nil); err == nil {
			t.Fatal("bad budget accepted")
		}
	}
	ok(goals.Start(strings.Repeat("é", 2000), DefaultGoalBudget(), nil))
	if goal := ok(goals.Complete([]string{"report.md"})); goal.Status != GoalCompleted {
		t.Fatal(goal)
	}
	_, err = goals.Complete([]string{"again"})
	refused(t, err, "not active")
}

func TestGoalFilesFailClosed(t *testing.T) {
	state := t.TempDir()
	goals := NewGoals(state)
	mustGoal(t)(goals.Start("keep", DefaultGoalBudget(), nil))
	saved, _ := os.ReadFile(goals.Path())
	for data, part := range map[string]string{
		"{}":                                  "invalid schema",
		`{"version":2,"goal":null}`:           "not supported",
		`{"version":1,"goal":null,"extra":1}`: "invalid schema",
		strings.Replace(string(saved), `"active"`, `"running"`, 1): "invalid schema",
		strings.Repeat(" ", goalMaxFileBytes+1):                    "too large",
	} {
		testutil.Check(t, os.WriteFile(goals.Path(), []byte(data), 0o600))
		_, err := goals.Load()
		refused(t, err, part)
		if after, _ := os.ReadFile(goals.Path()); string(after) != data {
			t.Fatal("damaged file rewritten")
		}
	}
	testutil.Check(t, os.WriteFile(goals.Path(), saved, 0o600))
	testutil.Check(t, os.Chmod(goals.Path(), 0o640))
	_, err := goals.Load()
	refused(t, err, "owner-only")
	testutil.Check(t, os.Remove(goals.Path()))
	outside := filepath.Join(t.TempDir(), "outside")
	testutil.Check(t, os.WriteFile(outside, saved, 0o600))
	testutil.Check(t, os.Symlink(outside, goals.Path()))
	if _, err := goals.Load(); err == nil {
		t.Fatal("followed a link")
	}
	testutil.Check(t, os.Remove(goals.Path()))
	if err := syscall.Mkfifo(goals.Path(), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := goals.Load(); err == nil {
		t.Fatal("FIFO accepted")
	}
	lock := filepath.Join(state, "goal.lock")
	testutil.Check(t, os.Remove(goals.Path()))
	testutil.Check(t, os.Link(lock, lock+".other"))
	_, err = goals.Start("x", DefaultGoalBudget(), nil)
	refused(t, err, "private and owned")
}

func TestGoalSessionsAndConcurrentTurns(t *testing.T) {
	state := t.TempDir()
	for _, bad := range []string{"", "../x", "a.b", strings.Repeat("a", 129)} {
		if _, err := SessionGoals(state, bad); err == nil {
			t.Fatal("bad session accepted", bad)
		}
	}
	first, _ := SessionGoals(state, "session-a")
	second, _ := SessionGoals(state, "session-b")
	mustGoal(t)(first.Start("first", DefaultGoalBudget(), nil))
	if goal, _ := second.Load(); goal != nil {
		t.Fatal("sessions share a goal")
	}
	var group sync.WaitGroup
	for range 4 {
		group.Go(func() {
			for range 15 {
				if _, err := first.RecordTurn(2); err != nil {
					t.Error(err)
				}
			}
		})
	}
	group.Wait()
	goal, _ := first.Load()
	if goal.Turns != 60 || goal.Tokens != 120 {
		t.Fatalf("lost turns: %+v", goal)
	}
}

func TestGoalTemplatesKeepBuiltinsSeparate(t *testing.T) {
	templates := NewGoalTemplates(filepath.Join(t.TempDir(), "state"))
	list, err := templates.List()
	if err != nil || len(list) != 7 || list[0].Name != "solve" || list[6].Name != "document" {
		t.Fatal(list, err)
	}
	for _, template := range list {
		if !template.Builtin || utf8.RuneCountInString(template.Objective) > GoalObjectiveChars {
			t.Fatal(template.Name)
		}
	}
	saved, err := templates.Save(" Ship ", "Ship", "Finish.", DefaultGoalBudget())
	if err != nil || saved.Name != "ship" || saved.Builtin {
		t.Fatal(saved, err)
	}
	_, err = templates.Save("ship", "Again", "No.", DefaultGoalBudget())
	refused(t, err, "already exists")
	_, err = templates.Save("quality", "Again", "No.", DefaultGoalBudget())
	refused(t, err, "already exists")
	_, err = templates.Update("quality", "No.")
	refused(t, err, "cannot be edited")
	refused(t, templates.Delete("quality"), "cannot be deleted")
	refused(t, templates.Delete("missing"), "no custom goal")
	if updated, err := templates.Update("ship", "Ship docs."); err != nil || updated.Title != "Ship" {
		t.Fatal(updated, err)
	}
	if err := templates.Delete("ship"); err != nil {
		t.Fatal(err)
	}
	if found, err := templates.Get("ship"); found != nil || err != nil {
		t.Fatal(found, err)
	}
}

func TestGoalsMatchRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	steps := []map[string]any{
		{"do": "load"},
		{"do": "templates"},
		{"do": "start", "objective": "  first "},
		{"do": "start", "objective": "second"},
		{"do": "turn", "tokens": 5},
		{"do": "retry"}, {"do": "retry"}, {"do": "resume"},
		{"do": "replace", "objective": "third", "budget": map[string]any{"max_tokens": 7, "max_retries": 0}},
		{"do": "tasks", "digest": "d"},
		{"do": "pause"}, {"do": "resume"},
		{"do": "turn", "tokens": 9}, {"do": "resume"},
		{"do": "replace", "objective": "fourth"},
		{"do": "tasks", "digest": "other"}, {"do": "resume"},
		{"do": "replace", "objective": "fifth"},
		{"do": "uncertain", "reason": " wrote "}, {"do": "resume"}, {"do": "stop", "reason": "x"},
		{"do": "replace", "objective": "sixth"},
		{"do": "complete", "outputs": []string{}},
		{"do": "complete", "outputs": []string{"out.md"}},
		{"do": "clear"}, {"do": "pause"},
		{"do": "save", "name": "Ship", "title": "T", "objective": "O"},
		{"do": "save", "name": "bad name", "title": "T", "objective": "O"},
		{"do": "update", "name": "ship", "objective": "New"},
		{"do": "update", "name": "solve", "objective": "New"},
		{"do": "templates"},
		{"do": "delete", "name": "solve"},
		{"do": "start", "objective": "last"},
	}
	rustRoot, goRoot := t.TempDir(), t.TempDir()
	response, ok := parseArray(oracle.exchange(t, map[string]any{"op": "goals", "root": rustRoot, "steps": steps}))
	if !ok || len(response) != len(steps) {
		t.Fatal("oracle response")
	}
	goals, templates := NewGoals(goRoot), NewGoalTemplates(goRoot)
	for index, step := range steps {
		text := func(name string) string { value, _ := step[name].(string); return value }
		budget := DefaultGoalBudget()
		if raw, ok := step["budget"].(map[string]any); ok {
			budget = GoalBudget{uint64(raw["max_tokens"].(int)), uint32(raw["max_retries"].(int))}
		}
		var value any
		var err error
		switch text("do") {
		case "load":
			value, err = goals.Load()
		case "start":
			value, err = goals.Start(text("objective"), budget, nil)
		case "replace":
			digest := "d"
			value, err = goals.Replace(text("objective"), budget, &digest)
		case "turn":
			value, err = goals.RecordTurn(uint64(step["tokens"].(int)))
		case "retry":
			value, err = goals.RecordRetry()
		case "tasks":
			value, err = goals.CheckTasks(text("digest"))
		case "pause":
			value, err = goals.Pause()
		case "resume":
			value, err = goals.Resume()
		case "stop":
			value, err = goals.Stop(text("reason"))
		case "uncertain":
			value, err = goals.StopUncertain(text("reason"))
		case "complete":
			value, err = goals.Complete(step["outputs"].([]string))
		case "clear":
			err = goals.Clear()
		case "templates":
			value, err = templates.List()
		case "save":
			value, err = templates.Save(text("name"), text("title"), text("objective"), budget)
		case "update":
			value, err = templates.Update(text("name"), text("objective"))
		case "delete":
			err = templates.Delete(text("name"))
		}
		want, _ := parseObject(response[index])
		if err != nil {
			if message, _ := objectString(want, "error"); message != err.Error() {
				t.Fatalf("step %d: go %v, rust %s", index, err, response[index])
			}
			continue
		}
		got := goalComparable(string(mustJSON(value)))
		expected := goalComparable(string(want["value"]))
		if string(want["error"]) != "null" || !jsonEqual([]byte(got), []byte(expected)) {
			t.Fatalf("step %d:\ngo   %s\nrust %s", index, got, response[index])
		}
	}
	// Each side reads the files of the other.
	load := []map[string]any{{"do": "load"}, {"do": "templates"}}
	crossed, _ := parseArray(oracle.exchange(t, map[string]any{"op": "goals", "root": goRoot, "steps": load}))
	goGoal, _ := NewGoals(goRoot).Load()
	rustView, _ := parseObject(crossed[0])
	if !jsonEqual(mustJSON(goGoal), rustView["value"]) {
		t.Fatal("Rust cannot read the Go goal", string(crossed[0]))
	}
	rustGoal, err := NewGoals(rustRoot).Load()
	if err != nil || rustGoal.Objective != "last" {
		t.Fatal("Go cannot read the Rust goal", err)
	}
	goList, _ := NewGoalTemplates(goRoot).List()
	templateView, _ := parseObject(crossed[1])
	if !jsonEqual(mustJSON(goList), templateView["value"]) {
		t.Fatal("Rust cannot read Go templates")
	}
	if _, err := NewGoalTemplates(rustRoot).List(); err != nil {
		t.Fatal(err)
	}
}

// Identities and start times differ between runs.
func goalComparable(text string) string {
	text = goalIdentity.ReplaceAllString(text, `"id":"goal"`)
	return goalStarted.ReplaceAllString(text, `"started_at":0`)
}

var (
	goalIdentity = regexp.MustCompile(`"id":"goal-[0-9a-f]{16}"`)
	goalStarted  = regexp.MustCompile(`"started_at":[0-9]+`)
)

func TestGoalBudgetUpgradesOnlyTheOldDefault(t *testing.T) {
	for text, want := range map[string]uint64{
		`{"max_turns":40,"max_seconds":3600,"max_tokens":2000000,"max_retries":1}`: GoalMaxTokens,
		`{"max_turns":40,"max_tokens":100,"max_retries":1}`:                        100,
		`{"max_tokens":2000000,"max_retries":1}`:                                   2_000_000,
	} {
		var budget GoalBudget
		if err := protocol.Decode([]byte(text), &budget); err != nil || budget.MaxTokens != want {
			t.Fatal(text, budget, err)
		}
		if strings.Contains(string(mustJSON(budget)), "max_turns") {
			t.Fatal("legacy limit saved")
		}
	}
}
