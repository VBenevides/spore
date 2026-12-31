// Errors of a turn. Model and execution errors pass through unchanged.

package agent

import (
	"context"
	"errors"
	"fmt"
)

var (
	// ErrIncompleteResponse means that continuation made no progress.
	ErrIncompleteResponse = errors.New("response continuation retries failed or made no progress; the answer is incomplete")
	// ErrContextLimit means that the provider still rejected the context
	// after one forced compaction. It holds no provider text.
	ErrContextLimit = errors.New("model context limit exceeded after one compaction retry")
)

const cancelledReason = "cancelled"

// StoppedError is a turn that the agent ended.
type StoppedError struct {
	Reason string
	// Cause says why the turn was cancelled. It can be empty.
	Cause string
}

func (e *StoppedError) Error() string {
	if e.Cause != "" {
		return "agent stopped: " + e.Reason + ": " + e.Cause
	}
	return "agent stopped: " + e.Reason
}

func stopped(reason string) error { return &StoppedError{Reason: reason} }

// cancelledError takes the reason from context.Cause.
func cancelledError(ctx context.Context) error {
	err := &StoppedError{Reason: cancelledReason}
	if cause := context.Cause(ctx); cause != nil && cause != context.Canceled {
		err.Cause = cause.Error()
	}
	return err
}

// StorageError is a journal that cannot be written.
type StorageError struct{ Err error }

func (e *StorageError) Error() string { return e.Err.Error() }
func (e *StorageError) Unwrap() error { return e.Err }

// ContextRecoveryError means that forced compaction made no request that can
// be retried.
type ContextRecoveryError struct{ Reason string }

func (e *ContextRecoveryError) Error() string {
	return "model context limit recovery failed: " + e.Reason
}

// FinalizationError is a failure to save the duration of an interaction.
type FinalizationError struct {
	Source error
	Prior  error // nil when the interaction succeeded
}

func (e *FinalizationError) Error() string {
	prior := "none"
	if e.Prior != nil {
		prior = e.Prior.Error()
	}
	return fmt.Sprintf("cannot persist interaction duration: %v; prior outcome: %s", e.Source, prior)
}

func (e *FinalizationError) Unwrap() error { return e.Source }
