// Manual compaction: an immutable summary job and its later commit.

package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"slices"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

var errStaleCompaction = errors.New("context changed while compaction was running; the summary was discarded")

// CompactionJob is the input of one manual compaction. It shares no
// conversation state with the application, so it can run beside a turn.
type CompactionJob struct {
	sessionID       string
	baseHistoryLen  int
	baseRecordCount int
	run             func(context.Context, chan<- agent.Event) (preparedCompaction, error)
}

// preparedCompaction is a summary that is not committed yet. A regular summary
// carries request, a slim projection carries identity and messages.
type preparedCompaction struct {
	request  *models.Request
	summary  string
	identity jsontext.Value
	messages []models.Message
	usage    []models.Usage
}

// CompactionReport carries usage also when the summary failed.
type CompactionReport struct {
	job      CompactionJob
	prepared preparedCompaction
	err      error
}

// Usage lists the billed summary attempts.
func (r CompactionReport) Usage() []models.Usage { return r.prepared.usage }

// CompactionOutcome describes a committed compaction. Through is zero when the
// session keeps its pages and only the provider view changed.
type CompactionOutcome struct {
	Compacted  bool
	Projected  bool
	Through    uint64
	ActiveFrom uint64
}

// Run requests the summary.
func (j *CompactionJob) Run(ctx context.Context, events chan<- agent.Event) CompactionReport {
	prepared, err := j.run(models.WithConversation(ctx, j.sessionID), events)
	return CompactionReport{job: *j, prepared: prepared, err: err}
}

func (a *Application) compactionSystem() (string, error) {
	system, err := SystemWithSnapshot(&a.config, a.projectSnapshot)
	if err == nil && a.config.DelegationEnabled {
		system += DelegationInstructions(int(a.config.MaxSubagents))
	}
	return system, err
}

// CompactionJob captures the context to compact now, whatever the threshold.
func (a *Application) CompactionJob() (*CompactionJob, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.config.Provider == nil && a.config.Script == nil {
		return nil, errNoModel
	}
	system, err := a.compactionSystem()
	if err != nil {
		return nil, err
	}
	a.session.SyncExternal()
	history, err := a.session.History()
	if err != nil {
		return nil, err
	}
	records := a.session.Records()
	job := &CompactionJob{sessionID: a.sessionID, baseRecordCount: len(records)}
	model := a.provider.Model()
	var run func(context.Context, chan<- agent.Event) (preparedCompaction, error)
	if a.config.AgentBackend.Source("context") == agent.SourceSlim {
		// Only the active view is compacted, never the archived history.
		job.baseHistoryLen = len(history)
		view, err := a.agent.SlimContext(system, history, records)
		if err != nil {
			return nil, err
		}
		plan := agent.PrepareManualWithBudget(view.View, a.context.KeepRecentTokens(), int(model.OutputTokens), a.context.SummaryTokens())
		slim := &SlimContext{provider: a.provider}
		run = func(ctx context.Context, _ chan<- agent.Event) (preparedCompaction, error) {
			if plan == nil {
				return preparedCompaction{}, nil
			}
			messages, _, usage, err := slim.summarize(ctx, plan, view.View)
			if err != nil {
				return preparedCompaction{usage: usage}, err
			}
			return preparedCompaction{identity: view.Identity, messages: messages, usage: usage}, nil
		}
	} else {
		messages := slices.Clone(agent.LoadedCompactionHistory(records, history))
		job.baseHistoryLen = len(messages)
		request := models.Request{System: system, Messages: messages, Tools: []models.ToolDefinition{}, MaxOutputTokens: model.OutputTokens}
		fork := a.context.forkForCompaction()
		run = func(ctx context.Context, events chan<- agent.Event) (preparedCompaction, error) {
			if events == nil {
				events = eventsNone
			}
			usage := []models.Usage{}
			compacted, err := fork.recoverReporting(ctx, request, nil, events, false, &usage)
			prepared := preparedCompaction{usage: usage}
			if err != nil || compacted == nil {
				return prepared, err
			}
			prepared.request = compacted
			if summary := fork.CarriedSummary(); summary != nil {
				prepared.summary = *summary
			}
			return prepared, nil
		}
	}
	used := a.fallbackUsed
	job.run = func(ctx context.Context, events chan<- agent.Event) (preparedCompaction, error) {
		// A side call has no promotion sink, so its fallback must not redirect
		// the next turn.
		defer func() {
			if used != nil {
				used.Store(0)
			}
		}()
		return run(ctx, events)
	}
	return job, nil
}

// CommitCompaction applies a summary to the current session. Messages added
// since the job started stay after the compacted prefix. Usage is saved even
// when the summary failed or is rejected.
func (a *Application) CommitCompaction(report CompactionReport) (CompactionOutcome, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	var none CompactionOutcome
	if report.job.sessionID != a.sessionID {
		return none, errors.New("the active session changed while compaction was running")
	}
	prepared := report.prepared
	for _, entry := range prepared.usage {
		if err := a.session.Append(mustJSON(map[string]any{"type": "usage", "source": "compaction", "usage": entry})); err != nil {
			return none, err
		}
	}
	if report.err != nil {
		return none, report.err
	}
	if prepared.request == nil && prepared.identity == nil {
		return none, nil
	}
	a.session.SyncExternal()
	records := a.session.Records()
	if report.job.baseRecordCount > len(records) {
		return none, errStaleCompaction
	}
	for _, record := range records[report.job.baseRecordCount:] {
		switch agent.RecordKind(record) {
		case "context_checkpoint", "context_checkpoint_reset", "prompt_withdrawn":
			return none, errStaleCompaction
		case "pi_session":
			if prepared.identity != nil {
				return none, errStaleCompaction
			}
		}
	}
	history, err := a.session.History()
	if err != nil {
		return none, err
	}
	if prepared.request != nil {
		history = agent.LoadedCompactionHistory(records, history)
	}
	if len(history) < report.job.baseHistoryLen {
		return none, errStaleCompaction
	}
	tail := history[report.job.baseHistoryLen:]
	if prepared.request != nil {
		request := *prepared.request
		request.Messages = append(slices.Clip(request.Messages), tail...)
		if err := validateCompactedRequest(request, a.provider.Model()); err != nil {
			return none, errors.New("compacted request failed validation")
		}
		checkpoint, err := agent.CheckpointTransition(records, history, request.Messages)
		if err != nil || checkpoint == nil {
			return none, err
		}
		var preserved any
		if checkpoint.PreservedUsers != nil {
			preserved = checkpoint.PreservedUsers
		}
		if err := a.session.Append(mustJSON(map[string]any{
			"type": "context_checkpoint", "through": checkpoint.Through, "active_from": checkpoint.ActiveFrom,
			"summary": checkpoint.Summary, "preserved_users": preserved, "context_tokens": request.EstimatedTokens(),
		})); err != nil {
			return none, err
		}
		if history, err = a.session.History(); err != nil {
			return none, err
		}
		a.replaceHistoryLocked(history)
		a.context.applyCompactionSummary(prepared.summary)
		return CompactionOutcome{Compacted: true, Through: checkpoint.Through, ActiveFrom: checkpoint.ActiveFrom}, nil
	}
	system, err := a.compactionSystem()
	if err != nil {
		return none, err
	}
	if !jsonEqual(a.agent.CompactionIdentity(system), prepared.identity) {
		return none, errStaleCompaction
	}
	messages := append(slices.Clip(prepared.messages), tail...)
	request := a.agent.CompactedRequest(system, messages)
	if err := validateCompactedRequest(request, a.provider.Model()); err != nil {
		return none, errors.New("compacted request failed validation")
	}
	record, err := a.agent.SlimCheckpointRecord(prepared.identity, records, history, messages)
	if err != nil {
		return none, err
	}
	fields := members(record)
	fields["context_tokens"] = mustJSON(request.EstimatedTokens())
	if err := a.session.Append(mustJSON(fields)); err != nil {
		return none, err
	}
	a.replaceHistoryLocked(history)
	a.context.ResetCompactionMeasurement()
	return CompactionOutcome{Compacted: true, Projected: true}, nil
}
