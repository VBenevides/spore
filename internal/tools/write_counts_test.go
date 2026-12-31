package tools

import (
	"context"
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestWriteCountsAcrossDefaultPresets(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, c := range []struct {
			name, content string
			lines, bytes  int
		}{
			{"empty", "", 0, 0}, {"line", "one", 1, 3}, {"newline", "one\n", 1, 4}, {"unicode", "é界\n", 1, 6}, {"crlf", "one\r\ntwo\r\n", 2, 10},
			{"line_bound", strings.Repeat("x\n", 2001), 2001, 4002}, {"byte_bound", strings.Repeat("x", 60000), 1, 60000},
		} {
			t.Run(string(source)+"/"+c.name, func(t *testing.T) {
				root := t.TempDir()
				env := testEnvironment(t, root)
				tools := slimTools(t, agent.Composition{Preset: source}, root)
				arguments := fmt.Sprintf(`{"path":"file","content":%s}`, jsonString(c.content))
				reply := mustCall(t, tools, env, "write", arguments)
				for _, want := range []string{`Written: "file"`, fmt.Sprintf("Lines: %d", c.lines), fmt.Sprintf("Bytes: %d", c.bytes)} {
					if !strings.Contains(reply, want) {
						t.Fatal("missing count", want, reply)
					}
				}
				if len(reply) > 2048 || readFile(t, root, "file") != c.content {
					t.Fatal("output grew or content changed", len(reply))
				}
				// Counting must not read the file again or send another operation.
				fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "file written"}}}
				mustCall(t, tools, fake, "write", arguments)
				operations := fake.Operations()
				if len(operations) != 1 || operations[0].Kind != sandbox.OpWrite || operations[0].Content != c.content {
					t.Fatal("counting changed write execution", operations)
				}
			})
		}
	}
}

type rejectedCountWrite struct {
	sandbox.FakeEnvironment
	err error
}

func (e *rejectedCountWrite) Execute(context.Context, sandbox.Operation) (sandbox.Output, error) {
	return sandbox.Output{}, e.err
}

func TestWriteCountsDoNotClaimFailedWrites(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := slimTools(t, agent.Composition{Preset: source}, t.TempDir())
		for _, env := range []sandbox.Environment{&rejectedCountWrite{err: sandbox.ErrDenied}, &rejectedCountWrite{err: sandbox.ErrCancelled}, &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{ExitCode: 2, Stderr: "write failed"}}}} {
			reply, err := call(t, tools, env, "write", `{"path":"file","content":"one"}`)
			if err == nil || strings.Contains(reply+err.Error(), "Written:") || strings.Contains(reply+err.Error(), "Bytes:") {
				t.Fatal("unconfirmed write gained counts", reply, err)
			}
		}
	}
}

func TestExplicitLegacyWriteOutputOmitsCounts(t *testing.T) {
	legacy := agent.SourceSlim
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := slimTools(t, agent.Composition{Preset: source, ToolOutput: &legacy}, t.TempDir())
		env := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "file written"}}}
		reply := mustCall(t, tools, env, "write", `{"path":"file","content":"one\n"}`)
		if strings.Contains(reply, "Written:") || strings.Contains(reply, "Lines:") || strings.Contains(reply, "Bytes:") {
			t.Fatal("legacy format changed", reply)
		}
	}
}
