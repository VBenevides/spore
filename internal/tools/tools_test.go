package tools

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func call(t *testing.T, tools []agent.Tool, environment sandbox.Environment, name, args string) (string, error) {
	t.Helper()
	for _, tool := range tools {
		if tool.Definition().Name == name {
			return tool.Execute(context.Background(), jsontext.Value(args), environment)
		}
	}
	t.Fatalf("no tool %s", name)
	return "", nil
}

func mustCall(t *testing.T, tools []agent.Tool, environment sandbox.Environment, name, args string) string {
	t.Helper()
	output, err := call(t, tools, environment, name, args)
	if err != nil {
		t.Fatalf("%s %s: %v", name, args, err)
	}
	return output
}

func testEnvironment(t *testing.T, root string) sandbox.Environment {
	t.Helper()
	backend := &sandbox.DirectBackend{Worker: os.Args[0]}
	environment, err := backend.Create(context.Background(), sandbox.Profile{
		Workspace: root, Scratch: t.TempDir(),
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, environment.Shutdown()) })
	return environment
}

func writeFile(t *testing.T, root, name, content string) {
	t.Helper()
	if err := os.WriteFile(filepath.Join(root, name), []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func readFile(t *testing.T, root, name string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(root, name))
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func slimComposition(tools, schemas, output agent.Source) agent.Composition {
	return agent.Composition{Tools: &tools, ToolSchemas: &schemas, ToolOutput: &output}
}

func slimTools(t *testing.T, composition agent.Composition, root string) []agent.Tool {
	t.Helper()
	tools, err := Compose(composition, agent.PiAssets(root, []string{"read", "write", "edit", "bash"}))
	if err != nil {
		t.Fatal(err)
	}
	return tools
}

func TestDefinitionsStayWithinBudget(t *testing.T) {
	for _, tool := range Builtins() {
		definition := tool.Definition()
		size := len(definition.Description) + len(definition.Parameters)
		limit := map[string]int{"read": 580, "edit": 1250, "bash": 550, "search": 720}[definition.Name]
		if limit > 0 && size > limit {
			t.Errorf("%s definition is %d bytes, limit %d", definition.Name, size, limit)
		}
		description := agent.ToolDescription(tool)
		if description == "" || len([]rune(description)) > 200 {
			t.Errorf("%s short description: %q", definition.Name, description)
		}
		if snippet, ok := tool.(agent.Snippeter); ok {
			if len([]rune(snippet.PromptSnippet())) > 200 || strings.HasSuffix(description, "…") {
				t.Errorf("%s snippet too long or incomplete", definition.Name)
			}
		}
		switch definition.Name {
		case "read":
			if !strings.Contains(description, "receipts") {
				t.Error(description)
			}
		case "edit":
			if !strings.Contains(description, "consume") || !strings.Contains(definition.Description, "read") {
				t.Error(description, definition.Description)
			}
		case "bash":
			if !strings.Contains(description, "jobs") {
				t.Error(description)
			}
		}
	}
	read := Builtins()[0].Definition()
	for _, required := range []string{"PDF/DOCX/spreadsheets or directories", "versioned edit receipts", "offset/limit"} {
		if !strings.Contains(read.Description, required) {
			t.Error("read description missing", required)
		}
	}
	for _, dropped := range []string{"XLSX", "OCR", "64 MiB", "30-second", "10000 entries"} {
		if strings.Contains(read.Description, dropped) {
			t.Errorf("read description contains %q", dropped)
		}
	}
	edit := Builtins()[2].Definition()
	var schema map[string]any
	if err := json.Unmarshal(edit.Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	properties := schema["properties"].(map[string]any)
	edits := properties["edits"].(map[string]any)
	items := edits["items"].(map[string]any)
	itemProperties := items["properties"].(map[string]any)
	oldText := itemProperties["oldText"].(map[string]any)
	if description, ok := oldText["description"].(string); !ok || !strings.Contains(description, "Exact unique text") {
		t.Error("top-level oldText lost its description")
	}
	files := properties["files"].(map[string]any)
	entry := files["items"].(map[string]any)
	required := entry["required"].([]any)
	if len(required) != 1 || required[0] != "path" || entry["additionalProperties"] != nil {
		t.Error("nested file requirements differ", entry)
	}
	entryProperties := entry["properties"].(map[string]any)
	for _, field := range []string{"path", "edits"} {
		if entryProperties[field] == nil {
			t.Error("nested file lacks", field)
		}
	}
	nestedEdits := entryProperties["edits"].(map[string]any)["items"].(map[string]any)["required"].([]any)
	if len(nestedEdits) != 2 || nestedEdits[0] != "oldText" || nestedEdits[1] != "newText" {
		t.Error(nestedEdits)
	}
	entryText, _ := json.Marshal(entry)
	if strings.Contains(string(entryText), "description") {
		t.Errorf("nested entry has a description: %s", entryText)
	}
	if _, ok := edits["maxItems"]; ok {
		t.Error("edits has maxItems")
	}
}

func TestUnknownBuiltinFieldsFailBeforeExecution(t *testing.T) {
	for _, test := range []struct{ name, args string }{
		{"read", `{"path":"a","extra":true}`},
		{"write", `{"path":"a","content":"x","extra":true}`},
		{"search", `{"path":".","query":"x","extra":true}`},
		{"bash", `{"command":"true","extra":true}`},
		{"edit", `{"path":"a","old_text":"x","new_text":"y","extra":true}`},
		{"edit", `{"files":[{"path":"a","old_text":"x","new_text":"y","extra":true}]}`},
		{"edit", `{"path":"a","edits":[{"old_text":"x","new_text":"y","extra":true}]}`},
	} {
		environment := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{}}}
		_, err := call(t, Builtins(), environment, test.name, test.args)
		if err == nil {
			t.Errorf("%s accepted unknown field", test.name)
			continue
		}
		if !strings.Contains(err.Error(), "extra") && !strings.Contains(err.Error(), "unknown") &&
			!strings.Contains(err.Error(), "unexpected") {
			t.Errorf("%s error: %v", test.name, err)
		}
		if len(environment.Operations()) != 0 {
			t.Errorf("%s reached execution", test.name)
		}
	}
}

func TestCoreWorkflowEitherPreset(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := Builtins()
		if source == agent.SourceSlim {
			tools = slimTools(t, agent.Composition{Preset: source}, t.TempDir())
		}
		root := t.TempDir()
		environment := testEnvironment(t, root)
		writeFile(t, root, "file", "one\ntwo\n")
		mustCall(t, tools, environment, "write", `{"path":"other","content":"x\n"}`)
		mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":1}`)
		if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"two","newText":"hidden"}]}`); err == nil {
			t.Fatal("edit of hidden line succeeded")
		}
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)
		if got := readFile(t, root, "file"); got != "ONE\ntwo\n" {
			t.Fatalf("file %q", got)
		}
		output := mustCall(t, tools, environment, "bash", `{"command":"printf hello","timeout":2}`)
		if !strings.Contains(output, "hello") {
			t.Fatalf("bash output %q", output)
		}
	}
}

func TestRegularKeepsMultiFileEditsAndSubsecondTimeout(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "a", "one\n")
	writeFile(t, root, "b", "two\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	for _, path := range []string{"a", "b"} {
		mustCall(t, tools, environment, "read", `{"path":"`+path+`"}`)
	}
	mustCall(t, tools, environment, "edit", `{"files":[{"path":"a","edits":[{"oldText":"one","newText":"ONE"}]},{"path":"b","old_text":"two","new_text":"TWO"}]}`)
	if readFile(t, root, "a") != "ONE\n" || readFile(t, root, "b") != "TWO\n" {
		t.Fatal("batch edit mismatch")
	}
	mustCall(t, tools, environment, "edit", `{"path":"a","edits":[{"old_text":"ONE","newText":"done"}]}`)
	if readFile(t, root, "a") != "done\n" {
		t.Fatal("follow-up edit mismatch")
	}
	fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "ok", ExitCode: 0}}}
	mustCall(t, tools, fake, "bash", `{"command":"printf ok","timeout_ms":1}`)
	operations := fake.Operations()
	if len(operations) != 1 || operations[0].Kind != sandbox.OpShell || operations[0].TimeoutMS != 1 {
		t.Fatalf("operations %+v", operations)
	}
}

func TestReadCapAndNoHiddenReceipts(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, limit := range []string{"", `,"limit":10000`} {
			root := t.TempDir()
			var text strings.Builder
			for index := 1; index <= 2200; index++ {
				text.WriteString("row ")
				text.WriteString(intText(index))
				text.WriteByte('\n')
			}
			writeFile(t, root, "file", text.String())
			environment := testEnvironment(t, root)
			tools := Builtins()
			if source == agent.SourceSlim {
				tools = slimTools(t, agent.Composition{Preset: source}, root)
			}
			output := mustCall(t, tools, environment, "read", `{"path":"file"`+limit+`}`)
			if !strings.Contains(output, "row 2000") || strings.Contains(output, "row 2001") {
				t.Fatalf("source %s limit %q read cap wrong", source, limit)
			}
			if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"row 2100","newText":"hidden"}]}`); err == nil {
				t.Fatal("hidden line acquired a receipt", source, limit)
			}
			assertEditContents(t, root, text.String())
		}
	}
}

func TestPiLimits(t *testing.T) {
	tool := Builtins()[3]
	for _, test := range []struct {
		args     string
		expected uint64
	}{
		{`{"command":"printf done"}`, 300_000},
		{`{"command":"printf done","timeout_ms":3600001}`, 3_600_001},
		{`{"command":"printf done","timeout_ms":2147483647}`, 2_147_483_647},
	} {
		fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{}}}
		if _, err := tool.Execute(context.Background(), jsontext.Value(test.args), fake); err != nil {
			t.Fatal(err)
		}
		operations := fake.Operations()
		if len(operations) != 1 || operations[0].TimeoutMS != test.expected {
			t.Fatalf("%s: %+v", test.args, operations)
		}
	}
	fake := &sandbox.FakeEnvironment{}
	_, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"printf done","timeout_ms":0}`), fake)
	if err == nil || !strings.Contains(err.Error(), "shell timeout_ms must be between 1 and") {
		t.Fatalf("zero timeout: %v", err)
	}
	if len(fake.Operations()) != 0 {
		t.Fatal("zero timeout ran")
	}
	fake = &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "done\n"}}}
	if _, err := tool.Execute(context.Background(), jsontext.Value(`{"command":"pwd"}`), fake); err != nil {
		t.Fatal(err)
	}
	operations := fake.Operations()
	if len(operations) != 1 || operations[0].Kind != sandbox.OpInspect || operations[0].TimeoutMS != 120_000 {
		t.Fatalf("inspect %+v", operations)
	}
}

func TestSearchOutputFiftyKiB(t *testing.T) {
	tool := Builtins()[4]
	stdout := strings.Repeat("x", 50*1024)
	fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: stdout}}}
	output, err := tool.Execute(context.Background(), jsontext.Value(`{"path":".","query":"x"}`), fake)
	if err != nil || !strings.HasSuffix(output, stdout) || strings.Contains(output, "preview truncated") {
		t.Fatalf("search output cut: %d %v", len(output), err)
	}
}

func TestBatchEditAcceptsSixtyFiveHunks(t *testing.T) {
	root := t.TempDir()
	var content strings.Builder
	for index := 0; index < 65; index++ {
		fmt.Fprintf(&content, "entry-%03d\n", index)
	}
	writeFile(t, root, "file", content.String())
	environment := testEnvironment(t, root)
	tools := Builtins()
	mustCall(t, tools, environment, "read", `{"path":"file"}`)
	var edits []string
	for index := 0; index < 65; index++ {
		edits = append(edits, fmt.Sprintf(`{"old_text":"entry-%03d","new_text":"changed-%03d"}`, index, index))
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","edits":[`+strings.Join(edits, ",")+`]}`)
	if got := readFile(t, root, "file"); got != strings.ReplaceAll(content.String(), "entry-", "changed-") {
		t.Fatalf("unexpected edited content: %.80q", got)
	}
	wide := strings.Repeat("β", (51200-4)/2)
	writeFile(t, root, "wide", wide+"\n")
	output := mustCall(t, tools, environment, "read", `{"path":"wide"}`)
	if !strings.Contains(output, "Read-Range: 1-1") || !strings.HasSuffix(output, "1: "+wide+"\n") {
		t.Fatal("wide receipt missing")
	}
	mustCall(t, tools, environment, "edit", `{"path":"wide","old_text":"`+wide+`","new_text":"short"}`)
	if got := readFile(t, root, "wide"); got != "short\n" {
		t.Fatalf("wide edit %q", got)
	}
}

func intText(value int) string {
	if value == 0 {
		return "0"
	}
	var digits [20]byte
	index := len(digits)
	for value > 0 {
		index--
		digits[index] = byte('0' + value%10)
		value /= 10
	}
	return string(digits[index:])
}

func TestWriteReceipts(t *testing.T) {
	t.Run("edit after write", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		mustCall(t, tools, environment, "write", `{"path":"file","content":"one\ntwo\nthree\n"}`)
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"two","newText":"TWO"}]}`)
		if got := readFile(t, root, "file"); got != "one\nTWO\nthree\n" {
			t.Fatal(got)
		}
	})
	t.Run("shell change stale", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		mustCall(t, tools, environment, "write", `{"path":"file","content":"one\ntwo\n"}`)
		mustCall(t, tools, environment, "bash", `{"command":"printf 'one\\nchanged\\n' > file"}`)
		_, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"changed","newText":"unsafe"}]}`)
		if err == nil || !strings.Contains(err.Error(), "version changed") {
			t.Fatal(err)
		}
		if got := readFile(t, root, "file"); got != "one\nchanged\n" {
			t.Fatal(got)
		}
	})
	t.Run("external change rejected", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		mustCall(t, tools, environment, "write", `{"path":"file","content":"one\ntwo\n"}`)
		writeFile(t, root, "file", "one\ntwo\nextra\n")
		if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"two","newText":"TWO"}]}`); err == nil {
			t.Fatal("stale edit succeeded")
		}
		if got := readFile(t, root, "file"); got != "one\ntwo\nextra\n" {
			t.Fatal(got)
		}
	})
	t.Run("legacy edit does not grant next edit", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		output := agent.SourceSlim
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim, ToolOutput: &output}, root)
		mustCall(t, tools, environment, "write", `{"path":"file","content":"one\ntwo\nthree\n"}`)
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)
		_, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"two","newText":"TWO"}]}`)
		if err == nil || !strings.Contains(err.Error(), "read receipt missing") {
			t.Fatal(err)
		}
		if got := readFile(t, root, "file"); got != "ONE\ntwo\nthree\n" {
			t.Fatal(got)
		}
	})
	t.Run("second write replaces receipt", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		for _, content := range []string{"one\\n", "alpha\\nbeta\\n"} {
			mustCall(t, tools, environment, "write", `{"path":"file","content":"`+content+`"}`)
		}
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"beta","newText":"BETA"}]}`)
		if got := readFile(t, root, "file"); got != "alpha\nBETA\n" {
			t.Fatal(got)
		}
	})
	t.Run("empty write fill", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		mustCall(t, tools, environment, "write", `{"path":"file","content":""}`)
		mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"","newText":"filled\n"}]}`)
		if got := readFile(t, root, "file"); got != "filled\n" {
			t.Fatal(got)
		}
	})
	t.Run("large writes need real read", func(t *testing.T) {
		root := t.TempDir()
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		var many strings.Builder
		for index := 1; index <= 2001; index++ {
			many.WriteString("line ")
			many.WriteString(intText(index))
			many.WriteByte('\n')
		}
		long := strings.Repeat("x", 60*1024) + "\nend\n"
		for _, content := range []string{many.String(), long} {
			encoded, _ := json.Marshal(content, json.Deterministic(true))
			mustCall(t, tools, environment, "write", `{"path":"file","content":`+string(encoded)+`}`)
			_, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"end","newText":"END"}]}`)
			if err == nil || !strings.Contains(err.Error(), "read receipt missing") {
				t.Fatal(err)
			}
			if got := readFile(t, root, "file"); got != content {
				t.Fatal("content changed")
			}
		}
	})
	t.Run("failed write leaves no receipt", func(t *testing.T) {
		root := t.TempDir()
		writeFile(t, root, "file", "one\n")
		environment := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: agent.SourceSlim}, root)
		if _, err := call(t, tools, environment, "write", `{"path":"missing-dir/file","content":"x\\n"}`); err == nil {
			t.Fatal("write succeeded")
		}
		_, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`)
		if err == nil || !strings.Contains(err.Error(), "read receipt missing") {
			t.Fatal(err)
		}
		assertEditContents(t, root, "one\n")
	})
}

func TestNativeCombinations(t *testing.T) {
	for _, implementation := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		for _, schema := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
			for _, output := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
				root := t.TempDir()
				writeFile(t, root, "file", "one\ntwo\n")
				composition := slimComposition(implementation, schema, output)
				tools := slimTools(t, composition, root)
				if implementation == agent.SourceRegular {
					// Regular reads the native schema unless schemas are Pi.
					_ = tools
				}
				environment := testEnvironment(t, root)
				readOutput := mustCall(t, tools, environment, "read", `{"path":"file","offset":1,"limit":1}`)
				if !strings.Contains(readOutput, "one") || strings.Contains(readOutput, "two") {
					t.Fatalf("%s/%s/%s read %q", implementation, schema, output, readOutput)
				}
				editArgs := `{"path":"file","edits":[{"oldText":"two","newText":"hidden"}]}`
				if schema == agent.SourceRegular {
					editArgs = `{"path":"file","old_text":"two","new_text":"hidden"}`
				}
				if _, err := call(t, tools, environment, "edit", editArgs); err == nil {
					t.Fatalf("%s/%s/%s hidden edit accepted", implementation, schema, output)
				}
				assertEditContents(t, root, "one\ntwo\n")
				allowedArgs := `{"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}`
				if schema == agent.SourceRegular {
					allowedArgs = `{"path":"file","old_text":"one","new_text":"ONE"}`
				}
				mustCall(t, tools, environment, "edit", allowedArgs)
				if got := readFile(t, root, "file"); got != "ONE\ntwo\n" {
					t.Fatal(got)
				}
				_, err := call(t, tools, environment, "bash", `{"command":"printf diagnostic >&2; exit 7"}`)
				if err == nil || !strings.Contains(err.Error(), "7") || !strings.Contains(err.Error(), "diagnostic") {
					t.Fatalf("bash error %v", err)
				}
			}
		}
	}
}

func TestPiReadRejectsFalsyFields(t *testing.T) {
	root := t.TempDir()
	writeFile(t, root, "file", "")
	environment := testEnvironment(t, root)
	tools := slimTools(t, slimComposition(agent.SourceSlim, agent.SourceSlim, agent.SourceSlim), root)
	for _, args := range []string{`null`, `false`, `{}`, `{"path":null}`, `{"path":false}`, `{"path":0}`, `{"path":"file","unknown":true}`} {
		if _, err := call(t, tools, environment, "read", args); err == nil {
			t.Errorf("read %s succeeded", args)
		}
	}
	for _, field := range []string{"offset", "limit"} {
		for _, value := range []string{`null`, `false`, `0`, `-1`, `1.5`, `"1"`} {
			if _, err := call(t, tools, environment, "read", `{"path":"file","`+field+`":`+value+`}`); err == nil {
				t.Errorf("read %s=%s succeeded", field, value)
			}
		}
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"","newText":"unread"}]}`); err == nil {
		t.Fatal("empty edit without receipt accepted")
	}
	if output := mustCall(t, tools, environment, "read", `{"path":"file"}`); output != "" {
		t.Fatalf("empty read %q", output)
	}
	mustCall(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"","newText":"zero\nfalse\n"}]}`)
	if got := readFile(t, root, "file"); got != "zero\nfalse\n" {
		t.Fatal(got)
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"file","edits":[{"oldText":"zero","newText":"hidden"}]}`); err == nil {
		t.Fatal("hidden post-edit preview granted a receipt")
	}
}

func TestPiOutputKeepsPrivateCapture(t *testing.T) {
	root := t.TempDir()
	captures := t.TempDir()
	backend := &sandbox.DirectBackend{Worker: os.Args[0]}
	environment, err := backend.Create(context.Background(), sandbox.Profile{
		Workspace: root, Scratch: captures, ReadOnlyRoots: []string{captures},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, environment.Shutdown)
	composition := slimComposition(agent.SourceSlim, agent.SourceSlim, agent.SourceSlim)
	tools := slimTools(t, composition, root)
	text := mustCall(t, tools, environment, "bash", `{"command":"printf captured-output"}`)
	if !strings.Contains(text, "captured-output") || !strings.Contains(text, "Private raw capture: ") {
		t.Fatalf("capture text %q", text)
	}
	_, rest, _ := strings.Cut(text, "Private raw capture: ")
	reference, _, _ := strings.Cut(rest, ". Retained")
	if !strings.HasPrefix(reference, captures) {
		t.Fatalf("reference %q", reference)
	}
	data, err := os.ReadFile(reference)
	if err != nil {
		t.Fatal(err)
	}
	var raw map[string]any
	if err := json.Unmarshal(data, &raw); err != nil {
		t.Fatal(err)
	}
	if raw["stdout"] != "captured-output" || raw["stderr"] != "" || raw["exit_code"] != float64(0) || raw["truncated"] != false {
		t.Fatalf("raw capture %v", raw)
	}
}
