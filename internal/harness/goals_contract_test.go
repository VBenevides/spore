package harness

import (
	"os"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
)

func TestGoalFailedWriteKeepsTheRecord(t *testing.T) {
	if os.Geteuid() == 0 {
		t.Skip("root can write anywhere")
	}
	state := t.TempDir()
	goals := NewGoals(state)
	ok := mustGoal(t)
	ok(goals.Start("previous record", DefaultGoalBudget(), nil))
	previous, err := os.ReadFile(goals.Path())
	must(t, err)
	_, err = goals.update(func(goal *Goal) error {
		goal.Turns++
		return os.Chmod(state, 0o500)
	})
	must(t, os.Chmod(state, 0o700))
	after, _ := os.ReadFile(goals.Path())
	if err == nil || string(after) != string(previous) {
		t.Fatal("a failed write changed the record", err)
	}
	if got := ok(goals.RecordTurn(2)); got.Turns != 1 {
		t.Fatal(got)
	}
	if _, err := goals.Complete(nil); err == nil {
		t.Fatal("completed without outputs")
	}
	if got := ok(goals.RecordTurn(2)); got.Turns != 2 {
		t.Fatal(got)
	}
	must(t, goals.Clear())
	must(t, goals.Clear())
	_, err = goals.Pause()
	if err == nil {
		t.Fatal("paused a cleared goal")
	}
	ok(goals.Start("next record", DefaultGoalBudget(), nil))
}

func TestGoalLegacyLimitsDoNotBlockResume(t *testing.T) {
	goals := NewGoals(t.TempDir())
	started := uint64(time.Now().Unix() - 100_000)
	ok := mustGoal(t)
	first := ok(goals.Start("finish the work", DefaultGoalBudget(), nil))
	saved, err := goals.read()
	must(t, err)
	saved.Goal.StartedAt, saved.Goal.Turns, saved.Goal.Tokens = started, 500, 2_986
	saved.Goal.Status, saved.Goal.StopReason = GoalStopped, ptr("time budget exhausted")
	data := string(mustJSON(saved))
	budget := string(mustJSON(first.Budget))
	legacy := strings.Replace(data, budget, `{"max_turns":40,"max_seconds":3600,"max_tokens":2000000,"max_retries":1}`, 1)
	if legacy == data {
		t.Fatal("no budget in", data)
	}
	must(t, os.WriteFile(goals.Path(), []byte(legacy), 0o600))
	resumed := ok(goals.Resume())
	if resumed.Status != GoalActive || resumed.Turns != 500 || resumed.StartedAt != started || resumed.Budget.MaxTokens != GoalMaxTokens {
		t.Fatalf("%+v", resumed)
	}
	if got := ok(goals.RecordTurn(1)); got.Status != GoalActive {
		t.Fatal(got)
	}
	after, _ := os.ReadFile(goals.Path())
	if strings.Contains(string(after), "max_turns") || strings.Contains(string(after), "max_seconds") {
		t.Fatal(string(after))
	}
}

func TestGoalBuiltinTemplateContracts(t *testing.T) {
	templates := NewGoalTemplates(t.TempDir())
	get := func(name string) string {
		t.Helper()
		template, err := templates.Get(name)
		if err != nil || template == nil || !template.Builtin || utf8.RuneCountInString(template.Objective) > GoalObjectiveChars {
			t.Fatal(name, err)
		}
		return template.Objective
	}
	contains := func(name, text string, parts ...string) {
		t.Helper()
		for _, part := range parts {
			if !strings.Contains(text, part) {
				t.Error(name, "lacks", part)
			}
		}
	}
	excludes := func(name, text string, parts ...string) {
		t.Helper()
		for _, part := range parts {
			if strings.Contains(text, part) {
				t.Error(name, "has", part)
			}
		}
	}
	skill := func(path string, parts ...string) {
		t.Helper()
		data, err := os.ReadFile("../../skills/" + path)
		must(t, err)
		contains(path, string(data), parts...)
	}
	contains("solve", get("solve"), "/skill:todo-solver", "A blocked item does not stop independent items",
		"no executable item remains", "save a checkpoint and continue across compaction without either terminal marker")
	skill("todo-solver/SKILL.md", "Context-window pressure is not a blocker", "emit neither terminal marker")
	for _, focus := range []string{"security", "performance", "architecture"} {
		name := focus + "-analysis"
		contains(name, get(name), "/skill:engineering-audit focus="+focus+" depth=deep", "Do not modify product code",
			"/skill:todo-planner", strings.ToUpper(focus)+"_ANALYSIS_TODO.md")
	}
	review := get("full-analysis")
	contains("full-analysis", review,
		"full-scope review, or the user's explicit focus", "review file by file",
		"tracing callers, callees, data flow, normal and error paths", "every applicable check", "durable coverage ledger",
		"next batch to resume across turns", "/skill:todo-planner", "FULL_ANALYSIS_TODO.md", "every open point that needs fixing",
		"why it matters", "how to test it", "how to validate its performance impact",
		"full pass finds no new evidence-backed findings", "first pass alone is not sufficient", "Deduplicate known findings",
		"restart the confirmation pass", "Do not report GOAL_COMPLETE while coverage or confirmation is pending",
		"report the blocker and remaining work, not success", "cumulative goal token budget",
		"Context pressure is not a blocker: checkpoint and let the host compact and continue",
		"No new findings does not mean no unresolved findings",
		"reusable flow graph from entry points", "delegated-review and single-reviewer fallback rules",
		"compact checkpoints and complete pass reports", "Optimize after initial coverage",
		"/skill:engineering-audit", "is available and was loaded", "without claiming the skill ran",
		"Identify hot paths and optimization opportunities", "implement safe, evidence-backed optimizations",
		"explicitly authorized", "Preserve behavior and security controls", "measure performance before and after",
		"do not claim unverified gains", "Code smells do not block completion")
	excludes("full-analysis", review, "Do not modify product code")
	skill("engineering-audit/SKILL.md", "override representative sampling", "otherwise use `focus=all`", "every in-scope file",
		"every applicable checklist ID", "Resume pending coverage across turns",
		"full confirmation pass finds no new evidence-backed findings", "Remediation still requires separate authorization",
		"context-window pressure are unfinished work, not blockers", "The host compacts context automatically",
		"No model-callable compaction tool is required", "Resume from the checkpoint after compaction",
		"emit neither terminal marker", "cumulative goal token budget", "Do not predict a compaction failure from task size",
		"Host budgets and safety controls remain authoritative")
	skill("engineering-audit/references/review-workflow.md", "link shared dependencies instead of duplicating nodes",
		"Reconcile the graph with the full inventory", "Cached conclusions do not replace fresh confirmation inspection",
		"use one reviewer: the current agent executes the same branches sequentially",
		"Do not enable delegation, change configuration, increase limits", "Split the work into disjoint flows first",
		"concurrent children (default 2, plus the coordinator) within remaining budgets",
		"Do not assume the child inherits activated skills or references",
		"Children must not edit product code, the shared map, ledger, or reports", "Reject stale or unsupported conclusions",
		"Inspect cross-branch contracts centrally", "Do not apply child workspace changes",
		"Finish initial coverage before implementing authorized optimizations")
	quality := get("quality")
	contains("quality", quality, "Use only Ouro for this quality goal", "do not substitute another workflow",
		"If the skill or the ouro executable is unavailable, report the blocker and do not claim completion",
		"ouro quality --stage complete", "/skill:ouro-quality", "is available and was loaded", "Report any skill-loading failure",
		"bugs = 0", "vulnerabilities = 0", "security issues = 0", "Code smells do not block completion",
		"Do not suppress warnings, weaken gates")
	excludes("quality", quality, "engineering-audit", "code smells <=")
}
