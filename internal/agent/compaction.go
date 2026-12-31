package agent

import (
	"context"
	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/models"
)

// SlimContext is the active view that the provider sees, and the identity
// that restores it. It is not the full journal.
type SlimContext struct {
	Identity jsontext.Value
	View     []models.Message
}

// PreparedCompaction is a compacted prefix of a history snapshot. The current
// interaction stays in the live history.
type PreparedCompaction struct {
	Prefix  []models.Message
	Summary string
}

// CompactionResult is the report of a background summary. Usage is present
// also when the summary fails.
type CompactionResult struct {
	Prepared *PreparedCompaction
	Usage    []models.Usage
	Err      error
}

// BackgroundCompaction is running summary work. The owner cancels a job that
// it does not wait for.
type BackgroundCompaction struct {
	result <-chan CompactionResult
	cancel context.CancelFunc
}

// NewBackgroundCompaction wraps a task that sends one result.
func NewBackgroundCompaction(result <-chan CompactionResult, cancel context.CancelFunc) *BackgroundCompaction {
	return &BackgroundCompaction{result, cancel}
}

// Cancel stops the task.
func (c *BackgroundCompaction) Cancel() { c.cancel() }

// Wait returns the result one time.
func (c *BackgroundCompaction) Wait() CompactionResult {
	if c.result == nil {
		return CompactionResult{Err: models.InvalidError("background compaction was already consumed")}
	}
	result, ok := <-c.result
	c.result = nil
	if !ok {
		return CompactionResult{Err: models.InvalidError("background compaction task stopped before reporting")}
	}
	c.cancel()
	return result
}

// ContextPass makes the view of the history that the provider gets. Embed
// NoContext to keep the default of the methods that a pass does not need.
type ContextPass interface {
	// CompactionPolicy returns false when the pass has no host policy.
	CompactionPolicy() (CompactionPolicy, bool)
	// ResetCompactionMeasurement drops old usage after a committed
	// projection.
	ResetCompactionMeasurement()
	// ModelView derives a view and leaves the durable history.
	ModelView(request models.Request) (models.Request, error)
	// Prepare returns the request to send and the usage of its summaries,
	// also after a failure. records describe the loaded history. events can
	// be nil.
	Prepare(ctx context.Context, request models.Request, records []jsontext.Value, events chan<- Event) (models.Request, []models.Usage, error)
	// Recover forces one compaction after a context limit rejection. It
	// returns nil when no older interaction remains.
	Recover(ctx context.Context, request models.Request, records []jsontext.Value, events chan<- Event) (*models.Request, []models.Usage, error)
	// Observe takes the measured usage of the request that was answered.
	Observe(usage models.Usage)
	// CompactionRequestedNow reports a pending one-shot request.
	CompactionRequestedNow() bool
	// ParallelCompaction reports that compaction can run while the
	// interaction continues.
	ParallelCompaction() bool
	// StartBackgroundCompaction compacts the history before split. It
	// returns nil when no compaction is needed.
	StartBackgroundCompaction(ctx context.Context, request models.Request, records []jsontext.Value, split int, events chan<- Event) *BackgroundCompaction
	// CommitCompactionSummary runs after the checkpoint committed.
	CommitCompactionSummary(summary string)
	// BackgroundCompactionIsDurable reports that background compaction
	// replaces the durable history.
	BackgroundCompactionIsDurable() bool
	// CommitEphemeralCompaction commits a view that keeps the journal.
	CommitEphemeralCompaction(prepared PreparedCompaction, liveHistory []models.Message, interactionStart int) error
	// ValidateCompactedRequest checks the merged request before a commit.
	ValidateCompactedRequest(request models.Request) error
}

// NoContext is the pass that changes nothing.
type NoContext struct{}

func (NoContext) CompactionPolicy() (CompactionPolicy, bool)    { return CompactionPolicy{}, false }
func (NoContext) ResetCompactionMeasurement()                   {}
func (NoContext) Observe(models.Usage)                          {}
func (NoContext) CompactionRequestedNow() bool                  { return false }
func (NoContext) ParallelCompaction() bool                      { return false }
func (NoContext) CommitCompactionSummary(string)                {}
func (NoContext) BackgroundCompactionIsDurable() bool           { return true }
func (NoContext) ValidateCompactedRequest(models.Request) error { return nil }

func (NoContext) ModelView(request models.Request) (models.Request, error) { return request, nil }

func (NoContext) Prepare(_ context.Context, request models.Request, _ []jsontext.Value, _ chan<- Event) (models.Request, []models.Usage, error) {
	return request, nil, nil
}

func (NoContext) Recover(context.Context, models.Request, []jsontext.Value, chan<- Event) (*models.Request, []models.Usage, error) {
	return nil, nil, nil
}

func (NoContext) StartBackgroundCompaction(context.Context, models.Request, []jsontext.Value, int, chan<- Event) *BackgroundCompaction {
	return nil
}

func (NoContext) CommitEphemeralCompaction(PreparedCompaction, []models.Message, int) error {
	return models.InvalidError("this context pass does not support ephemeral background compaction")
}

var _ ContextPass = NoContext{}
