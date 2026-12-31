package server

import (
	"bufio"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

// toolServer runs one tool call and then replies "done" under a policy.
func toolServer(t *testing.T, mode policy.ApprovalMode, tool string, arguments map[string]any) (*Server, io.WriteCloser, *bufio.Reader, string) {
	t.Helper()
	call1, err := json.Marshal([]map[string]any{
		{"reply": map[string]any{"tool_calls": []any{map[string]any{"id": "one", "name": tool, "arguments": arguments}}, "stop_reason": "tool_use"}},
		{"reply": map[string]any{"text": "done"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	work := ""
	server, input, output, _ := startTestServer(t, string(call1), func(config *harness.Config) {
		config.DelegationEnabled, config.ApprovalPolicy = false, &mode
		work = config.Workspace
	})
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "work"}))
	return server, input, output, work
}

// runTool reads the turn. It answers each approval request with answer.
func runTool(t *testing.T, server *Server, input io.Writer, output *bufio.Reader, answer func(request map[string]any)) (asked []map[string]any, finished map[string]any, toolOutput string) {
	t.Helper()
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		data, _ := params["data"].(map[string]any)
		switch params["event"] {
		case "tool_approval_requested":
			request := data["request"].(map[string]any)
			asked = append(asked, request)
			if answer == nil {
				t.Fatal("unexpected approval request", request)
			}
			answer(request)
		case "tool_finished":
			encoded, _ := json.Marshal(data)
			toolOutput = string(encoded)
		case "turn_finished":
			return asked, data, toolOutput
		}
	}
}

func decide(t *testing.T, server *Server, input io.Writer, id string, request map[string]any, digest string, allow bool) {
	t.Helper()
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: protocol.ApproveToolCommand{
		Session: request["session"].(string), ID: request["id"].(string), Digest: digest, Allow: allow}})
}

func TestCommandsThatNeedNoApproval(t *testing.T) {
	for name, tc := range map[string]struct {
		mode    policy.ApprovalMode
		command string
	}{
		"lax safe":            {policy.ApprovalLax, "pwd"},
		"strict safe":         {policy.ApprovalStrict, "pwd"},
		"strict protected":    {policy.ApprovalStrict, "cat .env"},
		"lax null device":     {policy.ApprovalLax, "echo hi > /dev/null"},
		"strict grep pattern": {policy.ApprovalStrict, `grep -rn "//go:build" --include="*.go" .`},
	} {
		t.Run(name, func(t *testing.T) {
			server, input, output, work := toolServer(t, tc.mode, "bash", map[string]any{"command": tc.command})
			asked, finished, toolOutput := runTool(t, server, input, output, nil)
			if len(asked) != 0 || finished["status"] != "completed" {
				t.Fatal(asked, finished)
			}
			if tc.command == "pwd" && !strings.Contains(toolOutput, filepath.Base(work)) {
				t.Fatal(toolOutput, work)
			}
		})
	}
}

func TestLaxAsksForRiskyCommands(t *testing.T) {
	for command, risk := range map[string]string{"python fixture.py": "medium", "rm -rf /": "high"} {
		t.Run(risk, func(t *testing.T) {
			server, input, output, _ := toolServer(t, policy.ApprovalLax, "bash", map[string]any{"command": command})
			asked, finished, _ := runTool(t, server, input, output, func(request map[string]any) {
				decide(t, server, input, "deny", request, request["digest"].(string), false)
			})
			if len(asked) != 1 || asked[0]["risk"] != risk {
				t.Fatal(asked)
			}
			if command == "rm -rf /" && finished["status"] != "failed" {
				t.Fatal(finished)
			}
		})
	}
}

func TestApprovalRequiresTheExactIdentity(t *testing.T) {
	server, input, output, work := toolServer(t, policy.ApprovalLax, "write", map[string]any{"path": ".npmrc", "content": "one"})
	target := filepath.Join(work, ".npmrc")
	asked, finished, _ := runTool(t, server, input, output, func(request map[string]any) {
		if _, err := os.Stat(target); err == nil || request["session"] != server.app.SessionID() || request["default"] != "deny" {
			t.Fatal(request, err)
		}
		decide(t, server, input, "wrong", request, strings.Repeat("0", 64), true)
		if _, failed := func() (map[string]any, bool) {
			frame, _ := untilReply(t, output, "wrong")
			return frame, frame["error"] != nil
		}(); !failed {
			t.Fatal("a wrong digest was accepted")
		}
		decide(t, server, input, "allow", request, request["digest"].(string), true)
		if frame, _ := untilReply(t, output, "allow"); frame["error"] != nil {
			t.Fatal(frame)
		}
		decide(t, server, input, "duplicate", request, request["digest"].(string), true)
		if frame, _ := untilReply(t, output, "duplicate"); frame["error"] == nil {
			t.Fatal(frame)
		}
	})
	written, err := os.ReadFile(target)
	if len(asked) != 1 || finished["status"] != "completed" || string(written) != "one" {
		t.Fatal(asked, finished, string(written), err)
	}
}

func TestProtectedAndScratchWrites(t *testing.T) {
	for name, tc := range map[string]struct {
		mode policy.ApprovalMode
		path string
	}{
		"off protected write": {policy.ApprovalOff, ".npmrc"},
		"lax scratch write":   {policy.ApprovalLax, ".agent-work/plan.md"},
	} {
		t.Run(name, func(t *testing.T) {
			server, input, output, work := toolServer(t, tc.mode, "write", map[string]any{"path": tc.path, "content": "one"})
			asked, finished, _ := runTool(t, server, input, output, nil)
			written, err := os.ReadFile(filepath.Join(work, tc.path))
			if len(asked) != 0 || finished["status"] != "completed" || string(written) != "one" {
				t.Fatal(asked, finished, string(written), err)
			}
		})
	}
}

func TestOffStillRecordsTheCommandProfile(t *testing.T) {
	server, input, output, _ := toolServer(t, policy.ApprovalOff, "bash", map[string]any{"command": "pwd"})
	runTool(t, server, input, output, nil)
	entries := policy.OpenProfile(server.app.Config().StateDir).Entries()
	if len(entries) != 1 || entries[0].Command != "pwd" || entries[0].Mode != "off" ||
		entries[0].Lax != policy.VerdictPass || entries[0].Strict != policy.VerdictPass {
		t.Fatalf("%+v", entries)
	}
}
