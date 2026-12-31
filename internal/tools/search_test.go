package tools

import (
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestSearchExtendsNativeFeatures(t *testing.T) {
	root := t.TempDir()
	testutil.Check(t, os.MkdirAll(filepath.Join(root, "src/nested"), 0o700))
	writeFile(t, filepath.Join(root, "src"), "main.rs", "alpha one\nbeta two\nneedle café\ntail\n")
	writeFile(t, filepath.Join(root, "src"), "skip.rs", "alpha skip\n")
	environment := testEnvironment(t, root)
	tools := Builtins()
	search := tools[4]
	definition := search.Definition()
	var schema map[string]any
	if err := json.Unmarshal(definition.Parameters, &schema); err != nil {
		t.Fatal(err)
	}
	properties := schema["properties"].(map[string]any)
	for _, field := range []string{"query", "queries", "include", "exclude", "context", "files_only"} {
		if _, ok := properties[field]; !ok {
			t.Fatalf("missing %s", field)
		}
	}
	if !strings.Contains(definition.Description, "outcome") {
		t.Fatal(definition.Description)
	}
	if err := policy.NewToolPolicy(policy.ModePlan, "search").Authorize(context.Background(), "search", search.ReadOnly()); err != nil {
		t.Fatal(err)
	}
	output := mustCall(t, tools, environment, "search", `{"path":".","queries":["alpha","café"],"include":["src/**/*.rs"],"exclude":["**/skip.rs"],"context":1}`)
	var result map[string]any
	if err := json.Unmarshal([]byte(output), &result); err != nil {
		t.Fatal(err)
	}
	if result["backend"] != "builtin" || result["outcome"] != "matches" {
		t.Fatal(output)
	}
	matches := result["matches"].([]any)
	if len(matches) != 2 {
		t.Fatal(output)
	}
	second := matches[1].(map[string]any)
	if second["line"] != float64(3) || len(second["context"].([]any)) != 2 {
		t.Fatal(second)
	}
	rangeValue := second["range"].([]any)
	if len(rangeValue) != 2 || rangeValue[0] != float64(2) || rangeValue[1] != float64(4) {
		t.Fatal(second)
	}

	filesOnly := mustCall(t, tools, environment, "search", `{"path":".","query":"alpha","files_only":true}`)
	result = nil
	if err := json.Unmarshal([]byte(filesOnly), &result); err != nil {
		t.Fatal(err)
	}
	matches = result["matches"].([]any)
	if len(matches) != 2 {
		t.Fatal(filesOnly)
	}
	if _, ok := matches[0].(map[string]any)["line"]; ok {
		t.Fatal(filesOnly)
	}

	noMatch := mustCall(t, tools, environment, "search", `{"path":".","queries":["absent-one","absent-two"]}`)
	result = nil
	if err := json.Unmarshal([]byte(noMatch), &result); err != nil {
		t.Fatal(err)
	}
	if result["outcome"] != "no_match" || len(result["matches"].([]any)) != 0 || result["truncated"] != false {
		t.Fatal(noMatch)
	}

	for _, invalid := range []string{
		`{"path":".","query":"x","include":["["]}`,
		`{"path":".","query":"(","regex":true}`,
		`{"path":".","query":"x","exclude":["../escape"]}`,
	} {
		if _, err := call(t, tools, environment, "search", invalid); err == nil {
			t.Fatalf("invalid search accepted: %s", invalid)
		}
	}
}

func TestSearchValidationAndNoReceipts(t *testing.T) {
	fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{}}}
	tools := Builtins()
	for _, args := range []string{
		`{"path":".","query":"x","queries":["x"]}`,
		`{"path":".","queries":[]}`,
		`{"path":".","queries":[` + strings.Repeat(`"x",`, 16) + `"x"]}`,
		`{"path":".","query":""}`,
		`{"path":".","queries":["x",""]}`,
		`{"path":".","query":"x","context":21}`,
		`{"path":".","query":"x","files_only":"yes"}`,
		`{"path":".","query":"café","kind":"ast"}`,
		`{"path":".","query":"café","limit":0}`,
		`{"path":".","query":"café","command":"touch unexpected"}`,
	} {
		if _, err := call(t, tools, fake, "search", args); err == nil {
			t.Fatalf("invalid accepted: %s", args)
		}
	}
	if len(fake.Operations()) != 0 {
		t.Fatal("invalid search reached backend")
	}

	root := t.TempDir()
	writeFile(t, root, "large.txt", strings.Repeat("filler line\n", 2050)+"unique_old_value\n")
	environment := testEnvironment(t, root)
	tools = Builtins()
	output := mustCall(t, tools, environment, "search", `{"path":".","query":"unique_old_value"}`)
	if !strings.Contains(output, "unique_old_value") {
		t.Fatal(output)
	}
	if _, err := call(t, tools, environment, "edit", `{"path":"large.txt","old_text":"unique_old_value","new_text":"changed"}`); err == nil {
		t.Fatal("search preview authorized edit")
	}
	if !strings.Contains(readFile(t, root, "large.txt"), "unique_old_value") {
		t.Fatal("file changed")
	}
}

func TestSearchDoesNotCrossWorkspace(t *testing.T) {
	workspace := t.TempDir()
	outside := t.TempDir()
	writeFile(t, workspace, "example.rs", "fn greeting() {\n    // café\n}\n")
	writeFile(t, outside, "secret.rs", "café outside\n")
	environment := testEnvironment(t, workspace)
	tools := Builtins()
	search := tools[4]
	if !search.ReadOnly() {
		t.Fatal("search is not read only")
	}
	result := mustCall(t, tools, environment, "search", `{"path":".","query":"café","kind":"text"}`)
	if !strings.Contains(result, "example.rs") || !strings.Contains(result, "café") || strings.Contains(result, "secret.rs") {
		t.Fatal(result)
	}
	if _, err := call(t, tools, environment, "search", `{"path":`+jsonString(outside)+`,"query":"café","kind":"text"}`); err == nil {
		t.Fatal("outside search succeeded")
	}
	result = mustCall(t, tools, environment, "search", `{"path":".","query":"café"}`)
	var value map[string]any
	if err := json.Unmarshal([]byte(result), &value); err != nil {
		t.Fatal(err)
	}
	match := value["matches"].([]any)[0].(map[string]any)
	if match["line"] != float64(2) {
		t.Fatal(result)
	}
}
