package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func summaryReply(text, stop string, truncated bool) string {
	flag := "false"
	if truncated {
		flag = "true"
	}
	return `{"reply":{"text":"` + text + `","tool_calls":[],"stop_reason":"` + stop + `","truncated":` + flag +
		`,"usage":{"input_tokens":50,"output_tokens":10}}}`
}

// compactionApp opens a scripted session that already holds records.
func compactionApp(t *testing.T, slim bool, replies []string, records ...string) *Application {
	t.Helper()
	root := t.TempDir()
	script := filepath.Join(root, "script.json")
	if err := os.WriteFile(script, []byte("["+strings.Join(replies, ",")+"]"), 0o600); err != nil {
		t.Fatal(err)
	}
	app := liveApp(t, func(c *Config) {
		c.Script = &script
		c.CompactKeepRecent = 1
		if slim {
			c.AgentBackend.Preset = agent.SourceSlim
			c.CompactKeepRecent = 100_000
		}
	})
	appendRecords(t, app.session, records...)
	return app
}

func twoInteractions() []string {
	return []string{said("user", "old task"), said("assistant", "old answer"), said("user", "current task")}
}

func countRecords(app *Application, kind string) int {
	count := 0
	for _, record := range app.session.Records() {
		if agent.RecordKind(record) == kind {
			count++
		}
	}
	return count
}

func compact(t *testing.T, app *Application) (CompactionOutcome, CompactionReport, error) {
	t.Helper()
	job, err := app.CompactionJob()
	if err != nil {
		t.Fatal(err)
	}
	report := job.Run(t.Context(), nil)
	outcome, err := app.CommitCompaction(report)
	return outcome, report, err
}

func TestTwoInteractionsCompactAtOnce(t *testing.T) {
	app := compactionApp(t, false, []string{summaryReply("The old task is complete.", "end_turn", false)}, twoInteractions()...)
	outcome, report, err := compact(t, app)
	if err != nil || !outcome.Compacted || outcome.Projected || outcome.ActiveFrom <= outcome.Through {
		t.Fatal(outcome, err)
	}
	if len(report.Usage()) != 1 || report.Usage()[0].InputTokens != 50 ||
		countRecords(app, "context_checkpoint") != 1 || countRecords(app, "usage") != 1 {
		t.Fatal(report.Usage())
	}
	history, err := app.session.History()
	if err != nil || len(history) != 3 || !strings.Contains(history[0].Text, "The old task is complete.") ||
		history[1].Text != "old task" || history[2].Text != "current task" {
		t.Fatal(history, err)
	}
}

func TestOneInteractionCompactsNothing(t *testing.T) {
	app := compactionApp(t, false, nil, said("user", "only task"))
	outcome, report, err := compact(t, app)
	if err != nil || outcome.Compacted || len(report.Usage()) != 0 || countRecords(app, "context_checkpoint") != 0 {
		t.Fatal(outcome, err)
	}
}

func TestInvalidSummaryLeavesTheHistory(t *testing.T) {
	bad := summaryReply("", "end_turn", false)
	app := compactionApp(t, false, []string{bad, bad}, twoInteractions()...)
	before, _ := app.session.History()
	outcome, _, err := compact(t, app)
	after, _ := app.session.History()
	if err == nil || outcome.Compacted || countRecords(app, "context_checkpoint") != 0 || len(after) != len(before) {
		t.Fatal(outcome, err)
	}
}

func TestCompactionKeepsAMessageAddedBeforeTheCommit(t *testing.T) {
	app := compactionApp(t, false, []string{summaryReply("facts", "end_turn", false)}, twoInteractions()...)
	job, err := app.CompactionJob()
	if err != nil {
		t.Fatal(err)
	}
	report := job.Run(t.Context(), nil)
	appendRecords(t, app.session, said("assistant", "late answer"))
	if outcome, err := app.CommitCompaction(report); err != nil || !outcome.Compacted {
		t.Fatal(outcome, err)
	}
	history, _ := app.session.History()
	if last := history[len(history)-1]; last.Text != "late answer" {
		t.Fatal(history)
	}
}

func TestCompactionRefusesAPromptThatOverflowsTheWindow(t *testing.T) {
	for _, slim := range []bool{false, true} {
		app := compactionApp(t, slim, []string{summaryReply("facts", "end_turn", false)}, twoInteractions()...)
		job, err := app.CompactionJob()
		if err != nil {
			t.Fatal(err)
		}
		report := job.Run(t.Context(), nil)
		window := int(app.provider.Model().ContextTokens)
		appendRecords(t, app.session, said("assistant", strings.Repeat("x", window*5)))
		if outcome, err := app.CommitCompaction(report); err == nil {
			t.Fatal(slim, outcome)
		}
		if countRecords(app, "context_checkpoint")+countRecords(app, "pi_session") != 0 || countRecords(app, "usage") != 1 {
			t.Fatal(slim, "kept a checkpoint or lost the usage")
		}
	}
}

func TestSlimSummaryRetriesABadReply(t *testing.T) {
	for _, bad := range []string{summaryReply("", "end_turn", false), summaryReply("partial summary", "length", true)} {
		app := compactionApp(t, true, []string{bad, summaryReply("complete summary", "end_turn", false)},
			said("user", "first question"), said("assistant", "first answer"),
			said("user", "second question"), said("assistant", "second answer"))
		outcome, report, err := compact(t, app)
		if err != nil || !outcome.Projected || len(report.Usage()) != 2 || countRecords(app, "usage") != 2 {
			t.Fatal(outcome, len(report.Usage()), err)
		}
	}
}

func TestCompactionDiscardsASummaryOfAChangedContext(t *testing.T) {
	app := compactionApp(t, false, []string{summaryReply("facts", "end_turn", false)}, twoInteractions()...)
	job, err := app.CompactionJob()
	if err != nil {
		t.Fatal(err)
	}
	report := job.Run(t.Context(), nil)
	if err := app.session.Append(jsontext.Value(`{"type":"context_checkpoint_reset","through":1}`)); err != nil {
		t.Fatal(err)
	}
	if outcome, err := app.CommitCompaction(report); err == nil {
		t.Fatal(outcome)
	}
}
