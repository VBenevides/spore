package tools

import (
	"encoding/json/v2"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

func presetTools(t *testing.T, source agent.Source, root string) []agent.Tool {
	t.Helper()
	if source == agent.SourceRegular {
		return Builtins()
	}
	return slimTools(t, agent.Composition{Preset: source}, root)
}

func toolProperties(t *testing.T, tool agent.Tool) map[string]any {
	t.Helper()
	var schema map[string]any
	if err := json.Unmarshal(tool.Definition().Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	return schema["properties"].(map[string]any)
}

func TestRegularAdvertisesSlimCoreAndExtensions(t *testing.T) {
	regular := map[string]agent.Tool{}
	for _, tool := range Builtins() {
		regular[tool.Definition().Name] = tool
	}
	for _, slim := range presetTools(t, agent.SourceSlim, t.TempDir()) {
		name := slim.Definition().Name
		native := regular[name]
		if native == nil {
			t.Fatal("missing tool", name)
		}
		properties := toolProperties(t, native)
		for field := range toolProperties(t, slim) {
			if properties[field] == nil {
				t.Error(name, "missing field", field)
			}
		}
		if name == "edit" {
			direct := properties["edits"].(map[string]any)["items"].(map[string]any)["properties"].(map[string]any)
			batch := properties["files"].(map[string]any)["items"].(map[string]any)["properties"].(map[string]any)
			nested := batch["edits"].(map[string]any)["items"].(map[string]any)["properties"].(map[string]any)
			for _, field := range []string{"oldText", "newText"} {
				if direct[field] == nil || nested[field] == nil {
					t.Error("edit lacks common field", field)
				}
			}
		}
	}
	for _, field := range []string{"timeout", "timeout_ms", "reduce_output"} {
		if toolProperties(t, regular["bash"])[field] == nil {
			t.Error("bash lacks", field)
		}
	}
	for _, name := range []string{"search", "ast_search"} {
		if regular[name] == nil {
			t.Error("regular lacks extension", name)
		}
	}
}

func TestCoreOverridesRetainRegularExtensions(t *testing.T) {
	for _, schema := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, output := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
			composition := agent.Composition{ToolSchemas: &schema, ToolOutput: &output}
			tools, err := Compose(composition, agent.PiAssets("/workspace", []string{"read", "search", "jobs", "discover_tools"}))
			if err != nil {
				t.Fatal(err)
			}
			read, search := false, false
			for _, tool := range tools {
				switch tool.Definition().Name {
				case "search":
					search = true
				case "read":
					read = true
					if !tool.ReadOnly() {
						t.Error("read became writable")
					}
					if output == agent.SourceRegular && !tool.(agent.ParallelSafe).ParallelSafe() {
						t.Error("schema override disabled native parallel reads")
					}
				}
			}
			if !read || !search {
				t.Error("override removed regular tools", schema, output)
			}
		}
	}
}

func TestCoreAliasesRejectInvalidArgumentsBeforeExecution(t *testing.T) {
	cases := []struct{ name, args string }{
		{"bash", `{"command":"true","timeout":1,"timeout_ms":1000}`},
		{"bash", `{"command":"true","timeout":0}`},
		{"bash", `{"command":"true","timeout":1.5}`},
		{"bash", `{"command":"true","timeout":18446744073709551615}`},
		{"bash", `{"command":"true","timeout":1,"extra":true}`},
		{"edit", `{"path":"file","edits":[{"oldText":"one","old_text":"other","newText":"x"}]}`},
		{"edit", `{"path":"file","edits":[{"oldText":"one","newText":"x","new_text":"other"}]}`},
		{"edit", `{"path":"file","edits":[{"oldText":"one","newText":"x","extra":true}]}`},
		{"edit", `{"path":"file","old_text":"one","new_text":"x","edits":[{"oldText":"one","newText":"x"}]}`},
		{"read", `{"path":"file","extra":true}`},
		{"read", `{"path":"file","offset":0}`},
		{"read", `{"path":"file","limit":0}`},
		{"read", `{"path":"file","offset":1.5}`},
		{"read", `{"path":"file","limit":false}`},
		{"read", `{"path":"file","limit":null}`},
		{"read", `{"path":"file","offset":-1}`},
	}
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := presetTools(t, source, t.TempDir())
		for _, c := range cases {
			environment := &sandbox.FakeEnvironment{}
			if _, err := call(t, tools, environment, c.name, c.args); err == nil {
				t.Error(source, c.name, c.args, "was accepted")
			}
			if len(environment.Operations()) != 0 {
				t.Error("invalid arguments reached execution", source, c.name, c.args)
			}
		}
	}
}

func TestInvalidAliasesKeepNarrowReceipts(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		root := t.TempDir()
		writeFile(t, root, "file", "one\ntwo\n")
		environment := testEnvironment(t, root)
		tools := presetTools(t, source, root)
		mustCall(t, tools, environment, "read", `{"path":"file","limit":1}`)
		for _, args := range []string{
			`{"path":"file","edits":[{"oldText":"one","old_text":"two","newText":"wrong"}]}`,
			`{"path":"file","edits":[{"oldText":"one","newText":"wrong","new_text":"different"}]}`,
			`{"path":"file","edits":[{"oldText":"one","newText":"wrong","extra":true}]}`,
			`{"path":"file","edits":[{"oldText":"one","newText":"wrong"}],"old_text":"one","new_text":"different"}`,
		} {
			if _, err := call(t, tools, environment, "edit", args); err == nil {
				t.Error("invalid alias accepted", source, args)
			}
			assertEditContents(t, root, "one\ntwo\n")
		}
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)
		assertEditContents(t, root, "ONE\ntwo\n")
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		writeFile(t, root, "file", "changed\ntwo\n")
		if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"changed","newText":"stale"}]}`); err == nil {
			t.Fatal("stale file accepted", source)
		}
		assertEditContents(t, root, "changed\ntwo\n")
	}
}

func TestCommonEmptyFillAndSecondUnits(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		root := t.TempDir()
		writeFile(t, root, "file", "")
		environment := testEnvironment(t, root)
		tools := presetTools(t, source, root)
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"","newText":"filled\n"}]}`)
		assertEditContents(t, root, "filled\n")
		mustCall(t, tools, environment, "read", `{"path":"file"}`)
		if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"","newText":"not empty"}]}`); err == nil {
			t.Fatal("empty insertion into nonempty file", source)
		}
		assertEditContents(t, root, "filled\n")
		fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "ok"}}}
		mustCall(t, tools, fake, "bash", `{"command":"printf ok","timeout":2}`)
		operations := fake.Operations()
		if len(operations) != 1 || operations[0].Kind != sandbox.OpShell || operations[0].TimeoutMS != 2000 {
			t.Error(source, operations)
		}
	}
}

func TestSlimReadsRefuseMissingGiantAndStaleFiles(t *testing.T) {
	root := t.TempDir()
	environment := testEnvironment(t, root)
	tools := presetTools(t, agent.SourceSlim, root)
	if _, err := call(t, tools, environment, "read", `{"path":"missing"}`); err == nil {
		t.Fatal("missing read succeeded")
	}
	giant := strings.Repeat("x", 60000) + "\nlast\n"
	writeFile(t, root, "file", giant)
	read := mustCall(t, tools, environment, "read", `{"path":"file","limit":1}`)
	if !strings.Contains(read, "exceeds") && !strings.Contains(read, "truncated") {
		t.Fatal("partial line had no warning")
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"x","newText":"y"}]}`); err == nil {
		t.Fatal("partial giant line authorized edit")
	}
	assertEditContents(t, root, giant)
	writeFile(t, root, "file", "one\ntwo\n")
	mustCall(t, tools, environment, "read", `{"path":"file","offset":2,"limit":1}`)
	writeFile(t, root, "file", "one\nchanged\n")
	if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"changed","newText":"unsafe"}]}`); err == nil {
		t.Fatal("stale read authorized edit")
	}
	assertEditContents(t, root, "one\nchanged\n")
}
