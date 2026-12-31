package sandbox

import (
	"context"
	"slices"
	"sync"
)

// FakeEnvironment is a test fixture. It starts no process and reads no host
// file.
type FakeEnvironment struct {
	Outputs []Output
	// CaptureHost and CaptureInside answer CaptureDirectory.
	CaptureHost, CaptureInside string

	mu         sync.Mutex
	operations []Operation
}

// Operations returns the operations that ran.
func (f *FakeEnvironment) Operations() []Operation {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.operations)
}

func (f *FakeEnvironment) Isolation() Isolation { return Isolation{Backend: "fake"} }
func (f *FakeEnvironment) Workspace() string    { return "/workspace" }
func (f *FakeEnvironment) Quota() QuotaReport   { return QuotaReport{} }

func (f *FakeEnvironment) CaptureDirectory() (string, string) {
	return f.CaptureHost, f.CaptureInside
}

func (f *FakeEnvironment) Execute(ctx context.Context, operation Operation) (Output, error) {
	if ctx.Err() != nil {
		return Output{}, ErrCancelled
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.operations = append(f.operations, operation)
	if len(f.Outputs) == 0 {
		return Output{}, failed("unexpected execution; no fixture output")
	}
	output := f.Outputs[0]
	f.Outputs = f.Outputs[1:]
	return output, nil
}

func (f *FakeEnvironment) CodeSession(Runtime) (CodeSession, error) {
	return nil, denied("this environment does not support persistent code workers")
}

// Shutdown fails when the fixture has unused outputs.
func (f *FakeEnvironment) Shutdown() error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.Outputs) != 0 {
		return failed("unused execution outputs")
	}
	return nil
}

var _ Environment = (*FakeEnvironment)(nil)
