package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
	"github.com/VBenevides/spore/internal/tools"
)

func TestDiagnosticWrappersPreserveExplicitToolGuidance(t *testing.T) {
	config := DefaultConfig()
	config.PostEditDiagnostics = map[string]DiagnosticServer{
		"rs": {Configuration: "commands.json", Server: "demo", Language: "rust"},
	}
	original := tools.Builtins()
	wrapped := diagnosticsWrap(&config, original)
	for _, name := range []string{"edit", "write"} {
		var before, after agent.Tool
		for _, tool := range original {
			if tool.Definition().Name == name {
				before = tool
			}
		}
		for _, tool := range wrapped {
			if tool.Definition().Name == name {
				after = tool
			}
		}
		if before == nil || after == nil {
			t.Fatal(name)
		}
		snippet, _ := before.(agent.Snippeter)
		wrappedSnippet, _ := after.(agent.Snippeter)
		if snippet == nil || snippet.PromptSnippet() == "" {
			t.Fatal(name, "missing explicit snippet")
		}
		if wrappedSnippet == nil || wrappedSnippet.PromptSnippet() != snippet.PromptSnippet() {
			t.Fatal(name, "snippet changed")
		}
		if agent.ToolDescription(after) != agent.ToolDescription(before) {
			t.Fatal(name, "description changed")
		}
	}
}

type diagnosticsFixture struct {
	root        string
	config      Config
	environment sandbox.Environment
	tools       []agent.Tool
}

func setupDiagnostics(t *testing.T, mode, initial string) diagnosticsFixture {
	t.Helper()
	root := t.TempDir()
	fixture, err := os.ReadFile("../../tests/fixtures/lsp_server.py")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "fixture.py"), fixture, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "source.rs"), []byte(initial), 0o600); err != nil {
		t.Fatal(err)
	}
	commands := []byte(fmt.Sprintf(`{"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py",%q]}}}`, mode))
	if err := os.WriteFile(filepath.Join(root, "commands.json"), commands, 0o600); err != nil {
		t.Fatal(err)
	}
	canonical, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace = root
	config.StateDir = filepath.Join(root, "state")
	config.Tools = []string{"lsp"}
	config.ProjectTrust = []trust.Approval{approvalFor(canonical, "commands.json", commands)}
	config.PostEditDiagnostics = map[string]DiagnosticServer{
		"rs": {Configuration: "commands.json", Server: "demo", Language: "rust"},
	}
	if err := config.Validate(); err != nil {
		t.Fatal(err)
	}
	wrapped := diagnosticsWrap(&config, tools.Builtins())
	return diagnosticsFixture{root, config, directEnvironment(t, root), wrapped}
}

func diagnosticsTool(t *testing.T, fixture diagnosticsFixture, name string) agent.Tool {
	t.Helper()
	for _, tool := range fixture.tools {
		if tool.Definition().Name == name {
			return tool
		}
	}
	t.Fatal(name)
	return nil
}

func diagnosticsReport(t *testing.T, output string) map[string]any {
	t.Helper()
	parts := strings.Split(output, "[diagnostics]\n")
	if len(parts) != 2 {
		t.Fatal(output)
	}
	var report map[string]any
	if err := json.Unmarshal([]byte(parts[1]), &report); err != nil {
		t.Fatal(output, err)
	}
	return report
}

func executeTool(t *testing.T, tool agent.Tool, environment sandbox.Environment, arguments string) (string, error) {
	t.Helper()
	return tool.Execute(context.Background(), jsontext.Value(arguments), environment)
}

func TestDiagnosticsDistinguishNewAndExisting(t *testing.T) {
	fixture := setupDiagnostics(t, "normal", "// EXISTING\n")
	read := diagnosticsTool(t, fixture, "read")
	if _, err := executeTool(t, read, fixture.environment, `{"path":"source.rs"}`); err != nil {
		t.Fatal(err)
	}
	edit := diagnosticsTool(t, fixture, "edit")
	output, err := executeTool(t, edit, fixture.environment,
		`{"path":"source.rs","old_text":"EXISTING","new_text":"EXISTING NEW"}`)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if report["write_succeeded"] != true || report["existing_count"] != float64(1) {
		t.Fatal(report)
	}
	added := report["new"].([]any)
	if len(added) != 1 || added[0].(map[string]any)["message"] != "NEW" {
		t.Fatal(report)
	}
	if data, _ := os.ReadFile(fixture.root + "/source.rs"); string(data) != "// EXISTING NEW\n" {
		t.Fatal(string(data))
	}
}

func TestDiagnosticsFailuresDoNotFailSuccessfulWrite(t *testing.T) {
	fixture := setupDiagnostics(t, "fail_after", "// EXISTING\n")
	write := diagnosticsTool(t, fixture, "write")
	output, err := executeTool(t, write, fixture.environment, `{"path":"source.rs","content":"// NEW\n"}`)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if report["write_succeeded"] != true ||
		!strings.Contains(report["diagnostics_unavailable"].(string), "fixture diagnostic failure") {
		t.Fatal(report)
	}
	if data, _ := os.ReadFile(fixture.root + "/source.rs"); string(data) != "// NEW\n" {
		t.Fatal(string(data))
	}
	if _, err := executeTool(t, write, fixture.environment, `{"path":"missing/source.rs","content":"x"}`); err == nil {
		t.Fatal("failed write succeeded")
	}
}

func TestDiagnosticsUnavailableBaselineIsUnclassified(t *testing.T) {
	fixture := setupDiagnostics(t, "baseline_fail", "// BASELINE_FAIL\n")
	write := diagnosticsTool(t, fixture, "write")
	output, err := executeTool(t, write, fixture.environment, `{"path":"source.rs","content":"// NEW\n"}`)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if _, ok := report["baseline_error"].(string); !ok {
		t.Fatal(report)
	}
	if len(report["new"].([]any)) != 0 {
		t.Fatal(report)
	}
	unclassified := report["unclassified"].([]any)
	if len(unclassified) != 1 || unclassified[0].(map[string]any)["message"] != "NEW" {
		t.Fatal(report)
	}
}

func TestDiagnosticsUnchangedCancelAndUnmapped(t *testing.T) {
	fixture := setupDiagnostics(t, "normal", "// EXISTING\n")
	write := diagnosticsTool(t, fixture, "write")
	output, err := executeTool(t, write, fixture.environment, `{"path":"source.rs","content":"// EXISTING\n"}`)
	if err != nil || diagnosticsReport(t, output)["existing_count"] != float64(1) {
		t.Fatal(output, err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := write.Execute(ctx, jsontext.Value(`{"path":"source.rs","content":"// NEW\n"}`), fixture.environment); err == nil {
		t.Fatal("cancelled write succeeded")
	}
	if data, _ := os.ReadFile(fixture.root + "/source.rs"); string(data) != "// EXISTING\n" {
		t.Fatal(string(data))
	}
	output, err = executeTool(t, write, fixture.environment, `{"path":"notes.txt","content":"notes"}`)
	if err != nil || strings.Contains(output, "[diagnostics]") {
		t.Fatal(output, err)
	}
}

type cancelAfterWriteKey struct{}

type cancelAfterWrite struct {
	calls atomic.Int32
}

func (*cancelAfterWrite) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "write", Description: "", Parameters: jsontext.Value(`{}`)}
}
func (*cancelAfterWrite) ReadOnly() bool { return false }
func (c *cancelAfterWrite) Execute(ctx context.Context, _ jsontext.Value, _ sandbox.Environment) (string, error) {
	c.calls.Add(1)
	cancel, _ := ctx.Value(cancelAfterWriteKey{}).(context.CancelFunc)
	if cancel != nil {
		cancel()
	}
	return "file written", nil
}

func TestDiagnosticsCancellationAfterMutationDoesNotRepeatIt(t *testing.T) {
	config := DefaultConfig()
	config.Workspace = t.TempDir()
	config.Mode = policy.ModeExec
	config.Tools = []string{"lsp"}
	config.PostEditDiagnostics = map[string]DiagnosticServer{
		"rs": {Configuration: "missing.json", Server: "demo", Language: "rust"},
	}
	writer := cancelAfterWrite{}
	wrapper := &postEditDiagnostics{inner: &writer, config: &config}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	ctx = context.WithValue(ctx, cancelAfterWriteKey{}, context.CancelFunc(cancel))
	output, err := wrapper.Execute(ctx, jsontext.Value(`{"path":"source.rs","content":"// NEW\n"}`), &sandbox.FakeEnvironment{})
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if writer.calls.Load() != 1 || report["write_succeeded"] != true {
		t.Fatal(writer.calls.Load(), report)
	}
	if _, ok := report["diagnostics_unavailable"].(string); !ok {
		t.Fatal(report)
	}
}

type batchEdit struct {
	root  string
	calls *atomic.Int32
	fail  bool
}

func (batchEdit) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "edit", Description: "", Parameters: jsontext.Value(`{}`)}
}
func (batchEdit) ReadOnly() bool { return false }
func (b batchEdit) Execute(_ context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	b.calls.Add(1)
	object := members(arguments)
	if files, ok := objectArray(object, "files"); !ok || len(files) != 2 {
		return "", fmt.Errorf("unexpected arguments")
	}
	if err := os.WriteFile(b.root+"/source.rs", []byte("// EXISTING NEW\n"), 0o600); err != nil {
		return "", err
	}
	if b.fail {
		return "", webFailed("partial writes: source.rs; second.rs failed")
	}
	if err := os.WriteFile(b.root+"/second.rs", []byte("// EXISTING NEW\n"), 0o600); err != nil {
		return "", err
	}
	return "files edited", nil
}

func TestDiagnosticsBatchCollectsBothAndPreservesPartialFailure(t *testing.T) {
	fixture := setupDiagnostics(t, "normal", "// EXISTING\n")
	testutil.Check(t, os.WriteFile(fixture.root+"/second.rs", []byte("// EXISTING\n"), 0o600))
	calls := &atomic.Int32{}
	arguments := jsontext.Value(`{"files":[` +
		`{"path":"source.rs","old_text":"EXISTING","new_text":"EXISTING NEW"},` +
		`{"path":"second.rs","edits":[{"old_text":"EXISTING","new_text":"EXISTING NEW"}]}]}`)
	tool := &postEditDiagnostics{inner: batchEdit{fixture.root, calls, false}, config: &fixture.config}
	output, err := tool.Execute(context.Background(), arguments, fixture.environment)
	if err != nil {
		t.Fatal(err)
	}
	if calls.Load() != 1 {
		t.Fatal(calls.Load())
	}
	report := diagnosticsReport(t, output)
	for index, path := range []string{"source.rs", "second.rs"} {
		entry := report["files"].([]any)[index].(map[string]any)
		if entry["path"] != path || entry["existing_count"] != float64(1) ||
			entry["new"].([]any)[0].(map[string]any)["message"] != "NEW" {
			t.Fatal(report)
		}
	}
	tool.inner = batchEdit{fixture.root, calls, true}
	_, err = tool.Execute(context.Background(), arguments, fixture.environment)
	if err == nil || !strings.Contains(err.Error(), "partial writes: source.rs; second.rs failed") || calls.Load() != 2 {
		t.Fatal(err, calls.Load())
	}
}

func TestDiagnosticsStaleResponsesAreNotClassified(t *testing.T) {
	fixture := setupDiagnostics(t, "stale", "// EXISTING\n")
	write := diagnosticsTool(t, fixture, "write")
	output, err := executeTool(t, write, fixture.environment, `{"path":"source.rs","content":"// NEW\n"}`)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if report["write_succeeded"] != true ||
		!strings.Contains(report["diagnostics_unavailable"].(string), "stale") {
		t.Fatal(report)
	}
}

func TestDiagnosticsReuseServerAndWarnAfterCrash(t *testing.T) {
	fixture := setupDiagnostics(t, "starts", "// start\n")
	write := diagnosticsTool(t, fixture, "write")
	for index := 0; index < 10; index++ {
		output, err := executeTool(t, write, fixture.environment,
			fmt.Sprintf(`{"path":"source.rs","content":"// EDITED %d\n"}`, index))
		if err != nil || diagnosticsReport(t, output)["write_succeeded"] != true {
			t.Fatal(output, err)
		}
	}
	starts, _ := os.ReadFile(fixture.root + "/lsp-starts.log")
	if lines := strings.Count(strings.TrimSpace(string(starts)), "\n") + 1; lines != 1 {
		t.Fatal(string(starts))
	}

	crash := setupDiagnostics(t, "crash_once", "// initial\n")
	write = diagnosticsTool(t, crash, "write")
	output, err := executeTool(t, write, crash.environment, `{"path":"source.rs","content":"// NEW\n"}`)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if report["write_succeeded"] != true || !strings.Contains(fmt.Sprint(report["diagnostics_warning"]), "restarted") {
		t.Fatal(report)
	}
	starts, _ = os.ReadFile(crash.root + "/lsp-starts.log")
	if lines := strings.Count(strings.TrimSpace(string(starts)), "\n") + 1; lines != 2 {
		t.Fatal(string(starts))
	}
}

type diagnosticsFixedWrite struct{}

func (diagnosticsFixedWrite) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "write"}
}
func (diagnosticsFixedWrite) ReadOnly() bool { return false }
func (diagnosticsFixedWrite) Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error) {
	return "written", nil
}

func TestDiagnosticsReportBudgetUsesFallback(t *testing.T) {
	fixture := setupDiagnostics(t, "normal", "// EXISTING\n")
	items := make([]any, 0, 200)
	for index := 0; index < 200; index++ {
		items = append(items, map[string]any{
			"message": strings.Repeat("x", 120),
			"range":   map[string]any{"start": map[string]any{"line": 0, "character": 0}},
		})
	}
	environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{
		{Stdout: `{"result":[]}`},
		{Stdout: string(mustJSON(map[string]any{"result": items}))},
	}}
	tool := &postEditDiagnostics{inner: diagnosticsFixedWrite{}, config: &fixture.config}
	output, err := tool.Execute(context.Background(), jsontext.Value(`{"path":"source.rs","content":"// NEW\n"}`), environment)
	if err != nil {
		t.Fatal(err)
	}
	report := diagnosticsReport(t, output)
	if report["write_succeeded"] != true ||
		report["diagnostics_unavailable"] != "diagnostic report exceeds 12000 bytes; use the explicit LSP tool" {
		t.Fatal(report)
	}
}
