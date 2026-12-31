package harness

import (
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

type recordingEnvironment struct {
	sandbox.Environment
	operations []sandbox.Operation
	answer     string
}

func (r *recordingEnvironment) Execute(_ context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	r.operations = append(r.operations, operation)
	return sandbox.Output{Stdout: r.answer}, nil
}

func TestAdapterTools(t *testing.T) {
	workspace := t.TempDir()
	data := []byte(`{"debug":{"dap":{"program":"/usr/bin/dap","arguments":["-x"]}},"browser":{"web":{"program":"/usr/bin/web"}}}`)
	if err := os.MkdirAll(workspace+"/.spore", 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(workspace+"/.spore/commands.json", data, 0o600); err != nil {
		t.Fatal(err)
	}
	config := &Config{Workspace: workspace}
	environment := &recordingEnvironment{answer: `{"results":[]}`}
	run := func(tool interface {
		Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error)
	}, arguments string) (string, error) {
		return tool.Execute(context.Background(), jsontext.Value(arguments), environment)
	}
	debugger := NewDebugger(config)
	debug := `{"adapter":"dap","requests":[{"command":"threads"}]}`

	// An unreviewed adapter never reaches the sandbox.
	if _, err := run(debugger, debug); err == nil || len(environment.operations) != 0 {
		t.Fatal(err, environment.operations)
	}
	config.ProjectTrust = []trust.Approval{{ProjectRoot: workspace, Configuration: ".spore/commands.json",
		SHA256: fmt.Sprintf("%x", sha256.Sum256(data))}}

	if _, err := run(debugger, debug); err != nil {
		t.Fatal(err)
	}
	got := environment.operations[0]
	if got.Kind != sandbox.OpDebug || got.Program != "/usr/bin/dap" || strings.Join(got.Arguments, " ") != "-x" ||
		got.TimeoutMS != 10_000 || len(got.Messages) != 1 {
		t.Fatalf("%+v", got)
	}
	// A file with the section of the removed browser tool still loads, but the
	// section gives no command.
	_, err := config.ProjectCommand(".spore/commands.json", "browser", "web")
	refused(t, err, "unsupported project command family")

	for arguments, part := range map[string]string{
		`{"adapter":"dap","requests":[]}`:                                     "1 to 24",
		`{"adapter":"dap","requests":[{"command":"runInTerminal"}]}`:          "not allowed",
		`{"adapter":"dap","requests":[{}]}`:                                   "needs a command",
		`{"adapter":"dap","requests":[{"command":"evaluate"}]}`:               "expression",
		`{"adapter":"dap","requests":[{"command":"threads","arguments":1}]}`:  "object",
		`{"adapter":"dap","requests":[{"command":"threads"}],"timeout_ms":0}`: "timeout",
		`{"adapter":"dap","requests":[{"command":"threads"}],"extra":1}`:      "extra",
		`{"adapter":"web","requests":[{"command":"threads"}]}`:                "absent from approved",
	} {
		_, err := run(debugger, arguments)
		refused(t, err, part)
	}
	if len(environment.operations) != 1 {
		t.Fatal("a refused call reached the sandbox")
	}
}

func TestDebuggerRunsAnApprovedAdapter(t *testing.T) {
	workspace := t.TempDir()
	script, err := os.ReadFile("../../tests/fixtures/dap_adapter.py")
	if err != nil {
		t.Fatal(err)
	}
	commands := []byte(`{"debug":{"demo":{"program":"/usr/bin/python3","arguments":["adapter.py"]}}}`)
	for name, data := range map[string][]byte{"adapter.py": script, "commands.json": commands} {
		if err := os.WriteFile(workspace+"/"+name, data, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	canonical, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		t.Fatal(err)
	}
	config := &Config{Workspace: workspace, ProjectTrust: []trust.Approval{approvalFor(canonical, "commands.json", commands)}}
	tool, environment := NewDebugger(config), directEnvironment(t, workspace)
	ctx := context.Background()
	if tool.ReadOnly() || policy.NewToolPolicy(policy.ModePlan, "debugger").Authorize(ctx, "debugger", tool.ReadOnly()) == nil {
		t.Error("plan mode allowed the debugger")
	}
	if err := policy.NewToolPolicy(policy.ModeExec, "debugger").Authorize(ctx, "debugger", tool.ReadOnly()); err != nil {
		t.Error(err)
	}
	arguments := jsontext.Value(`{"configuration":"commands.json","adapter":"demo","requests":[{"command":"initialize","arguments":{}},{"command":"threads"},{"command":"evaluate","arguments":{"expression":"1+1"}}]}`)
	output, err := tool.Execute(ctx, arguments, environment)
	if err != nil {
		t.Fatal(err)
	}
	var result struct {
		Responses []struct {
			Body struct {
				Threads []struct {
					Name string `json:"name"`
				} `json:"threads"`
				Result string `json:"result"`
			} `json:"body"`
		} `json:"responses"`
	}
	if err := json.Unmarshal([]byte(output), &result); err != nil {
		t.Fatal(err)
	}
	if len(result.Responses) != 3 || result.Responses[1].Body.Threads[0].Name != "main" || result.Responses[2].Body.Result != "1" {
		t.Error(output)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := tool.Execute(cancelled, arguments, environment); err == nil {
		t.Error("a cancelled session ran")
	}
}
