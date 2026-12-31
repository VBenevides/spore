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
	"github.com/VBenevides/spore/internal/testutil"
)

func approvalFor(root, configuration string, data []byte) trust.Approval {
	return trust.Approval{ProjectRoot: root, Configuration: configuration, SHA256: fmt.Sprintf("%x", sha256.Sum256(data))}
}

func directEnvironment(t *testing.T, workspace string) sandbox.Environment {
	t.Helper()
	environment, err := (&sandbox.DirectBackend{}).Create(context.Background(),
		sandbox.Profile{Workspace: workspace, Scratch: filepath.Join(t.TempDir(), "scratch")})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Call(t, environment.Shutdown) })
	return environment
}

func lspHarnessFixture(t *testing.T, advanced bool) (string, Config, sandbox.Environment) {
	t.Helper()
	root, err := os.MkdirTemp("", "lsp-h-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(root)) })
	workspace := root + "/w"
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	fixture := "../../tests/fixtures/lsp_server.py"
	if advanced {
		fixture = "../../tests/fixtures/lsp_advanced.py"
	}
	data, err := os.ReadFile(fixture)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "fixture.py"), data, 0o600); err != nil {
		t.Fatal(err)
	}
	if advanced {
		testutil.Check(t, os.WriteFile(filepath.Join(workspace, "source.rs"), []byte("fn main() {}\n"), 0o600))
		testutil.Check(t, os.WriteFile(filepath.Join(workspace, "nested.rs"), []byte("fn nested() {}\n"), 0o600))
	} else {
		testutil.Check(t, os.WriteFile(filepath.Join(workspace, "source.rs"), []byte("fn main() {}\n"), 0o600))
	}
	commands := []byte(`{"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py"]}}}`)
	testutil.Check(t, os.WriteFile(filepath.Join(workspace, "commands.json"), commands, 0o600))
	canonical, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		t.Fatal(err)
	}
	config := DefaultConfig()
	config.Workspace = workspace
	config.Tools = append([]string{}, config.Tools...)
	config.Tools = append(config.Tools, "lsp")
	config.ProjectTrust = []trust.Approval{approvalFor(canonical, "commands.json", commands)}
	config.PostEditDiagnostics = map[string]DiagnosticServer{}
	if err := config.Validate(); err != nil {
		t.Fatal(err)
	}
	return workspace, config, directEnvironment(t, workspace)
}

func runLspTool(t *testing.T, tool *Lsp, environment sandbox.Environment, arguments string) (map[string]any, error) {
	out, err := tool.Execute(context.Background(), jsontext.Value(arguments), environment)
	if err != nil {
		return nil, err
	}
	var value map[string]any
	if err := json.Unmarshal([]byte(out), &value); err != nil {
		t.Fatal(out, err)
	}
	return value, nil
}

func TestLspAdvancedActionsAndPreviewOnlyRename(t *testing.T) {
	workspace, config, environment := lspHarnessFixture(t, true)
	tool := NewLsp(&config)
	definition := tool.Definition()
	var schema struct {
		Properties map[string]map[string]any `json:"properties"`
	}
	if err := json.Unmarshal(definition.Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	actions := schema.Properties["action"]["enum"].([]any)
	for _, action := range []string{"implementation", "type_definition", "signature_help", "document_symbols", "workspace_symbols", "formatting", "rename"} {
		found := false
		for _, value := range actions {
			found = found || value == action
		}
		if !found {
			t.Fatal(action)
		}
	}
	base := `{"configuration":"commands.json","server":"demo","path":"source.rs","language":"rust"`
	output, err := runLspTool(t, tool, environment, base+`,"action":"formatting"}`)
	if err != nil || len(output["result"].([]any)) != 2 {
		t.Fatal(output, err)
	}
	if data, _ := os.ReadFile(workspace + "/source.rs"); string(data) != "fn main() {}\n" {
		t.Fatal(string(data))
	}
	output, err = runLspTool(t, tool, environment, base+`,"action":"workspace_symbols","query":"many"}`)
	if err != nil || len(output["result"].([]any)) != 200 || output["truncated"] != true {
		t.Fatal(output, err)
	}
	if _, err := runLspTool(t, tool, environment, base+`,"action":"workspace_symbols"}`); err == nil {
		t.Fatal("missing query accepted")
	}
	rename, err := runLspTool(t, tool, environment, base+`,"action":"rename","new_name":"renamed"}`)
	if err != nil || rename["preview"] != true {
		t.Fatal(rename, err)
	}
	if rename["result"].(map[string]any)["preview"] != true {
		t.Fatal(rename)
	}
	if rename["result"].(map[string]any)["changes"].(map[string]any)["source.rs"] == nil {
		t.Fatal(rename)
	}
	encoded := string(mustJSON(rename))
	if strings.Contains(encoded, workspace) {
		t.Fatal(encoded)
	}
	if data, _ := os.ReadFile(workspace + "/source.rs"); string(data) != "fn main() {}\n" {
		t.Fatal(string(data))
	}
	for _, arguments := range []string{
		base + `,"action":"rename","new_name":"line\nbreak"}`,
		base + `,"action":"rename","new_name":"traversal"}`,
		base + `,"action":"hover","new_name":"unused"}`,
	} {
		if _, err := runLspTool(t, tool, environment, arguments); err == nil {
			t.Fatal(arguments)
		}
	}
}

func TestLspRequiresExecutionPermissionAndRechecksTrust(t *testing.T) {
	workspace, config, environment := lspHarnessFixture(t, false)
	arguments := `{"configuration":"commands.json","server":"demo","path":"source.rs","language":"rust","action":"hover"}`
	tool := NewLsp(&config)
	if tool.ReadOnly() {
		t.Fatal("lsp marked read-only")
	}
	if err := policy.NewToolPolicy(policy.ModePlan, "lsp").Authorize(context.Background(), "lsp", tool.ReadOnly()); err == nil {
		t.Fatal("plan mode allowed lsp")
	}
	config.ProjectTrust = nil
	untrusted := NewLsp(&config)
	if _, err := untrusted.Execute(context.Background(), jsontext.Value(arguments), environment); err == nil {
		t.Fatal("untrusted command ran")
	}
	config.ProjectTrust = []trust.Approval{approvalFor(filepath.Clean(workspace), "commands.json",
		[]byte(`{"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py"]}}}`))}
	config.ProjectTrust[0].ProjectRoot, _ = filepath.EvalSymlinks(workspace)
	trusted := NewLsp(&config)
	out, err := trusted.Execute(context.Background(), jsontext.Value(arguments), environment)
	if err != nil || !strings.Contains(out, "fn main()") {
		t.Fatal(out, err)
	}
	forged := `{"configuration":"commands.json","server":"demo","path":"source.rs","language":"rust","action":"hover","program":"/bin/sh"}`
	if _, err := trusted.Execute(context.Background(), jsontext.Value(forged), environment); err == nil {
		t.Fatal("forged field accepted")
	}
	testutil.Check(t, os.WriteFile(filepath.Join(workspace, "commands.json"), []byte("{}"), 0o600))
	if _, err := trusted.Execute(context.Background(), jsontext.Value(arguments), environment); err == nil {
		t.Fatal("changed configuration accepted")
	}
}
