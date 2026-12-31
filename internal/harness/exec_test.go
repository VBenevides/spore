package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

type execFixtureTool struct {
	fail  bool
	panic bool
}

func (execFixtureTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "bash", Parameters: jsontext.Value(`{}`)}
}
func (execFixtureTool) ReadOnly() bool { return false }
func (f execFixtureTool) Execute(_ context.Context, args jsontext.Value, _ sandbox.Environment) (string, error) {
	if f.panic {
		panic("fixture panic")
	}
	if f.fail {
		return "", sandbox.ErrFailed
	}
	value, _ := parseObject(args)
	command, _ := objectString(value, "command")
	return "ran: " + command, nil
}
func execRunner(t *testing.T, tool execFixtureTool, mode policy.Mode) (*agent.Agent, *models.Scripted) {
	t.Helper()
	provider := models.NewScripted(nil)
	runner, err := agent.New(provider, []agent.Tool{tool}, &sandbox.FakeEnvironment{}, policy.NewToolPolicy(mode, "bash"))
	if err != nil {
		t.Fatal(err)
	}
	return runner.ExecHandle(), provider
}
func TestUserExecLifecycleHasNoProviderOrConversation(t *testing.T) {
	for _, fail := range []bool{false, true} {
		runner, provider := execRunner(t, execFixtureTool{fail: fail}, policy.ModeExec)
		events := make(chan protocol.EventKind, 10)
		output, err := RunExec(context.Background(), "e1", runner, "echo hi", events)
		if (err != nil) != fail {
			t.Fatal(err)
		}
		if !fail && output != "ran: echo hi" {
			t.Fatal(output)
		}
		if len(provider.Requests()) != 0 {
			t.Fatal("user exec contacted provider")
		}
		if len(events) != 2 {
			t.Fatalf("internal tool events escaped exec wrapper: %d", len(events))
		}
		if started, ok := (<-events).(protocol.ExecStartedEvent); !ok || started.ID != "e1" || started.Command != "echo hi" {
			t.Fatal("start event lost")
		}
		if finished, ok := (<-events).(protocol.ExecFinishedEvent); !ok || finished.ID != "e1" || finished.IsError != fail {
			t.Fatal("finish event lost")
		}
	}
}

type execFixtureGate struct{}

func (execFixtureGate) Request(ctx context.Context, _ models.ToolCall, _ *policy.Ask, events chan<- agent.Event) (jsontext.Value, error) {
	select {
	case events <- agent.ApprovalRequestedEvent{Request: jsontext.Value(`42`)}:
	case <-ctx.Done():
		return nil, sandbox.ErrCancelled
	}
	return jsontext.Value(`{"ok":true}`), nil
}
func TestUserExecApprovalForwardingAndPolicy(t *testing.T) {
	runner, _ := execRunner(t, execFixtureTool{}, policy.ModeExec)
	runner.SetApprovals(execFixtureGate{})
	events := make(chan protocol.EventKind, 10)
	if _, err := RunExec(context.Background(), "e", runner, "echo hi", events); err != nil {
		t.Fatal(err)
	}
	<-events
	if notice, ok := (<-events).(protocol.NoticeEvent); !ok || !strings.Contains(notice.Message, "malformed") {
		t.Fatal("malformed approval not reported")
	}
	denied, _ := execRunner(t, execFixtureTool{}, policy.ModePlan)
	if _, err := RunExec(context.Background(), "e", denied, "echo hi", events); err == nil {
		t.Fatal("user exec bypassed plan policy")
	}
}
func TestUserExecCancellationAndPanicDrain(t *testing.T) {
	runner, _ := execRunner(t, execFixtureTool{}, policy.ModeExec)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := RunExec(ctx, "e", runner, "echo hi", make(chan protocol.EventKind)); !errors.Is(err, models.ErrCancelled) {
		t.Fatal(err)
	}
	if _, err := RunExec(context.Background(), "e", runner, "echo hi", nil); !errors.Is(err, models.ErrCancelled) {
		t.Fatal("missing client accepted")
	}
	panicRunner, _ := execRunner(t, execFixtureTool{panic: true}, policy.ModeExec)
	func() {
		defer func() {
			if recover() == nil {
				t.Error("exec panic did not reach application barrier")
			}
		}()
		// Discarded on purpose: the call must panic.
		_, _ = RunExec(context.Background(), "e", panicRunner, "echo hi", make(chan protocol.EventKind, 10))
	}()
}
