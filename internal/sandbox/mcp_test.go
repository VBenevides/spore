package sandbox

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func mcpFixture(t *testing.T) (string, Profile) {
	t.Helper()
	root := t.TempDir()
	workspace := root + "/w"
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile("../../tests/fixtures/mcp_server.py")
	if err != nil {
		t.Fatal(err)
	}
	write(t, workspace+"/fixture.py", string(data), 0o600)
	return workspace, Profile{Workspace: workspace, Scratch: root + "/s"}
}

func mcpRequest(mode, action string, schema jsontext.Value, arguments, uri, prompt string) Operation {
	var tool *string
	if len(schema) > 0 {
		name := "touch"
		tool = &name
	}
	if arguments == "" {
		arguments = "{}"
	}
	return Operation{Kind: OpMCP, Program: "/usr/bin/python3", Arguments: []string{"fixture.py", mode},
		Action: action, Tool: tool, ToolArguments: jsontext.Value(arguments),
		ExpectedSchema: schema, URI: uri, Prompt: prompt}
}

func mcpJSON(t *testing.T, text string) map[string]any {
	t.Helper()
	var value map[string]any
	if err := json.Unmarshal([]byte(text), &value); err != nil {
		t.Fatalf("decode %q: %v", text, err)
	}
	return value
}

func mcpCatalogSchema(t *testing.T, text string) jsontext.Value {
	t.Helper()
	catalog, ok := rawObject([]byte(text))
	if !ok {
		t.Fatal(text)
	}
	tools, ok := rawArray(catalog["tools"])
	if !ok || len(tools) == 0 {
		t.Fatal(text)
	}
	return rawClone(tools[0])
}

func mcpExercise(t *testing.T, backend string) {
	sandboxed := backend == "bubblewrap"
	workspace, profile := mcpFixture(t)
	environment := create(t, backend, profile)
	output, err := exec1(environment, mcpRequest("request", "", nil, "", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	schema := mcpCatalogSchema(t, output.Stdout)
	output, err = exec1(environment, mcpRequest("normal", "", schema, "", "", ""))
	if err != nil || output.ExitCode != 0 {
		t.Fatal(output, err)
	}
	if effects, _ := os.ReadFile(workspace + "/effects"); string(effects) != "one\n" {
		t.Fatal(string(effects))
	}
	output, err = exec1(environment, mcpRequest("error", "", schema, "", "", ""))
	if err != nil || output.ExitCode != 1 || !contains(output.Stdout, "isError") {
		t.Fatal(output, err)
	}
	write(t, workspace+"/changed", "", 0o600)
	if _, err := exec1(environment, mcpRequest("normal", "", schema, "", "", "")); err == nil {
		t.Fatal("changed tool schema accepted")
	}
	testutil.Check(t, os.Remove(workspace+"/changed"))
	for _, mode := range []string{"version", "malformed", "oversized"} {
		if _, err := exec1(environment, mcpRequest(mode, "", nil, "", "", "")); err == nil {
			t.Fatal(mode)
		}
	}
	if sandboxed {
		host := t.TempDir()
		forbidden := host + "/must-not-write"
		escape := mcpRequest("escape", "", schema, "", "", "")
		escape.Arguments = append(escape.Arguments, forbidden)
		output, err := exec1(environment, escape)
		if err != nil || contains(output.Stdout, "escaped") {
			t.Fatal(output, err)
		}
		if _, err := os.Stat(forbidden); err == nil {
			t.Fatal("sandbox escape wrote a host file")
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := environment.Execute(ctx, mcpRequest("normal", "", schema, "", "", "")); err == nil {
		t.Fatal("cancelled MCP succeeded")
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func contains(text, part string) bool {
	for index := 0; index+len(part) <= len(text); index++ {
		if text[index:index+len(part)] == part {
			return true
		}
	}
	return false
}

func TestMCPBoundedStdioDiscoveryCallsAndServerRequests(t *testing.T) {
	mcpExercise(t, "none")
}

func TestMCPBubblewrapWorker(t *testing.T) {
	if _, err := systemProgram("bwrap"); err != nil {
		t.Skip(err)
	}
	mcpExercise(t, "bubblewrap")
}

func TestMCPTimeoutDoesNotReplayEffect(t *testing.T) {
	workspace, profile := mcpFixture(t)
	environment := create(t, "none", profile)
	output, err := exec1(environment, mcpRequest("normal", "", nil, "", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	schema := mcpCatalogSchema(t, output.Stdout)
	if _, err := exec1(environment, mcpRequest("timeout", "", schema, "", "", "")); err == nil {
		t.Fatal("timeout MCP succeeded")
	}
	if effects, _ := os.ReadFile(workspace + "/effects"); string(effects) != "one\n" {
		t.Fatal(string(effects))
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestMCPBoundedResourcesPromptsAndBlobMarkers(t *testing.T) {
	_, profile := mcpFixture(t)
	environment := create(t, "none", profile)
	output, err := exec1(environment, mcpRequest("normal", "resources", nil, "", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	resources := mcpJSON(t, output.Stdout)
	if resources["resources"].([]any)[0].(map[string]any)["uri"] != "fixture://resource/one" ||
		len(resources["resources"].([]any)) != 2 {
		t.Fatal(resources)
	}
	output, err = exec1(environment, mcpRequest("normal", "read_resource", nil, "", "fixture://resource/one", ""))
	if err != nil || mcpJSON(t, output.Stdout)["contents"].([]any)[0].(map[string]any)["text"] != "fixture resource text\n" {
		t.Fatal(output, err)
	}
	output, err = exec1(environment, mcpRequest("resource-blob", "read_resource", nil, "", "fixture://resource/one", ""))
	if err != nil {
		t.Fatal(err)
	}
	blob := mcpJSON(t, output.Stdout)["contents"].([]any)[0].(map[string]any)["blob"].(string)
	if !contains(blob, "omitted") || contains(blob, "c2VjcmV0") {
		t.Fatal(blob)
	}
	output, err = exec1(environment, mcpRequest("normal", "prompts", nil, "", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	prompts := mcpJSON(t, output.Stdout)
	entry := prompts["prompts"].([]any)[0].(map[string]any)
	if entry["name"] != "review" || entry["arguments"].([]any)[0].(map[string]any)["required"] != true {
		t.Fatal(prompts)
	}
	output, err = exec1(environment, mcpRequest("normal", "get_prompt", nil, `{"path":"README.md","focus":"tests"}`, "", "review"))
	if err != nil || !contains(mcpJSON(t, output.Stdout)["messages"].([]any)[0].(map[string]any)["content"].(map[string]any)["text"].(string), "README.md") {
		t.Fatal(output, err)
	}
	rejections := []struct {
		mode, action, uri, prompt string
	}{
		{"resource-bad-uri", "resources", "", ""},
		{"resource-oversized", "read_resource", "fixture://resource/one", ""},
		{"resource-invalid-json", "read_resource", "fixture://resource/one", ""},
		{"many-resources", "resources", "", ""},
		{"prompt-bad-name", "prompts", "", ""},
		{"many-prompts", "prompts", "", ""},
		{"prompt-many-messages", "get_prompt", "", "review"},
		{"prompt-oversized-message", "get_prompt", "", "review"},
		{"prompt-oversized-total", "get_prompt", "", "review"},
		{"prompt-invalid-json", "get_prompt", "", "review"},
	}
	for _, r := range rejections {
		if _, err := exec1(environment, mcpRequest(r.mode, r.action, nil, "", r.uri, r.prompt)); err == nil {
			t.Fatal(r.mode)
		}
	}
	if _, err := exec1(environment, mcpRequest("normal", "read_resource", nil, "", "fixture://resource/one#fragment", "")); err == nil {
		t.Fatal("URI fragment accepted")
	}
	if _, err := exec1(environment, mcpRequest("no-resources", "resources", nil, "", "", "")); err == nil {
		t.Fatal("resources listed without capability")
	}
	if _, err := exec1(environment, mcpRequest("normal", "prompts", nil, "", "", "")); err != nil {
		t.Fatal(err)
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestMCPArgumentAndInjectionBounds(t *testing.T) {
	_, profile := mcpFixture(t)
	environment := create(t, "none", profile)
	output, err := exec1(environment, mcpRequest("normal", "", nil, "", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	schema := mcpCatalogSchema(t, output.Stdout)
	for _, action := range []string{"call", "tools", "resources", "prompts"} {
		bad := mcpRequest("normal", action, schema, `{"x":"`+string(make([]byte, 16001))+`"}`, "", "")
		if _, err := exec1(environment, bad); err == nil {
			t.Fatal(action)
		}
	}
	invalid := []Operation{
		{Kind: OpMCP, Program: "relative", Action: "tools"},
		{Kind: OpMCP, Program: "/usr/bin/python3", Arguments: []string{"fixture.py"}, Action: "call", Tool: ptr("bad name"), ExpectedSchema: schema},
		{Kind: OpMCP, Program: "/usr/bin/python3", Arguments: []string{"fixture.py"}, Action: "read_resource", URI: "relative"},
		{Kind: OpMCP, Program: "/usr/bin/python3", Arguments: []string{"fixture.py"}, Action: "read_resource", URI: "https://user:pass@example.com/x"},
	}
	for _, operation := range invalid {
		if _, err := exec1(environment, operation); err == nil {
			t.Fatal(operation)
		}
	}
	for _, mode := range []string{"resource-injection", "prompt-injection"} {
		action, uri := "read_resource", "fixture://resource/one"
		if mode == "prompt-injection" {
			action, uri = "get_prompt", "fixture://resource/one"
		}
		arguments := ""
		prompt := ""
		if mode == "prompt-injection" {
			uri, prompt = "", "review"
		}
		output, err := exec1(environment, mcpRequest(mode, action, nil, arguments, uri, prompt))
		if err != nil || contains(output.Stdout, "\x1b") || contains(output.Stdout, "\x00") {
			t.Fatal(output, err)
		}
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func ptr[T any](value T) *T { return &value }
