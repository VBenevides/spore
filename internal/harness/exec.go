// User shell work has its own lifecycle and never appends to a chat journal.
package harness

import (
	"context"
	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type execStore struct{ records []jsontext.Value }

func (s *execStore) Append(record jsontext.Value) error {
	s.records = append(s.records, record.Clone())
	return nil
}
func (s *execStore) Records() []jsontext.Value { return s.records }
func (s *execStore) RecordCount() int          { return len(s.records) }
func sendExecEvent(ctx context.Context, events chan<- protocol.EventKind, event protocol.EventKind) error {
	if events == nil {
		return models.ErrCancelled
	}
	select {
	case events <- event:
		return nil
	case <-ctx.Done():
		return models.ErrCancelled
	}
}

// RunExec forwards lifecycle and approval events only. The supplied agent must
// retain the host policy and sandbox; no provider or durable session is selected.
func RunExec(ctx context.Context, id string, runner *agent.Agent, command string, events chan<- protocol.EventKind) (string, error) {
	if err := sendExecEvent(ctx, events, protocol.ExecStartedEvent{ID: id, Command: command}); err != nil {
		return "", err
	}
	operation, cancel := context.WithCancel(ctx)
	defer cancel()
	agentEvents := make(chan agent.Event, 32)
	forwarded := make(chan error, 1)
	go func() {
		var failure error
		for event := range agentEvents {
			if request, ok := event.(agent.ApprovalRequestedEvent); ok && failure == nil {
				var approval protocol.ApprovalRequest
				var output protocol.EventKind
				if protocol.Decode(request.Request, &approval) == nil {
					output = protocol.ToolApprovalRequestedEvent{Request: approval}
				} else {
					output = protocol.NoticeEvent{Message: "approval request was malformed"}
				}
				if err := sendExecEvent(operation, events, output); err != nil {
					failure = err
					cancel()
				}
			}
		}
		forwarded <- failure
	}()
	var output string
	var outcome error
	var forwardingError error
	func() {
		defer func() { close(agentEvents); forwardingError = <-forwarded }()
		turn := agent.Turn{Store: &execStore{}}
		output, outcome = runner.Exec(operation, command, &turn, agentEvents)
	}()
	if forwardingError != nil {
		return "", forwardingError
	}
	report := output
	if outcome != nil {
		report = outcome.Error()
	}
	if err := sendExecEvent(ctx, events, protocol.ExecFinishedEvent{ID: id, Output: report, IsError: outcome != nil}); err != nil {
		return "", err
	}
	return output, outcome
}
