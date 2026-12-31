package tools

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestAliasNormalizationMatrix(t *testing.T) {
	groups := []struct {
		tool, field, base string
		aliases           []string
	}{
		{"read", "path", `{"path":"file","offset":1,"limit":1}`, []string{"file_path", "filePath", "filename", "file", "absolute_path"}},
		{"write", "path", `{"path":"file","content":""}`, []string{"file_path", "filePath", "filename", "file", "absolute_path"}},
		{"edit", "path", `{"path":"file","old_text":"one","new_text":""}`, []string{"file_path", "filePath", "filename", "file", "absolute_path"}},
		{"bash", "command", `{"command":"true"}`, []string{"cmd", "script"}},
		{"bash", "timeout", `{"command":"true","timeout":2}`, []string{"timeout_seconds", "timeoutSeconds", "timeout_sec"}},
		{"read", "offset", `{"path":"file","offset":1}`, []string{"start_line", "line"}},
		{"read", "limit", `{"path":"file","limit":1}`, []string{"lines", "max_lines"}},
		{"write", "content", `{"path":"file","content":""}`, []string{"contents", "text", "data"}},
		{"edit", "old_text", `{"path":"file","old_text":"one","new_text":""}`, []string{"oldText", "old_string", "old_str", "old"}},
		{"edit", "new_text", `{"path":"file","old_text":"one","new_text":""}`, []string{"newText", "new_string", "new_str", "new"}},
	}
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := presetTools(t, source, t.TempDir())
		for _, g := range groups {
			var normalizer agent.ArgumentNormalizer
			for _, tool := range tools {
				if tool.Definition().Name == g.tool {
					normalizer = tool.(agent.ArgumentNormalizer)
				}
			}
			for _, alias := range g.aliases {
				t.Run(string(source)+"/"+g.tool+"/"+alias, func(t *testing.T) {
					canonical, _ := jsonParseObject(jsontext.Value(g.base))
					for _, value := range []string{string(canonical[g.field]), `null`, `false`, `0`, `""`, `[]`, `{}`, `1.5`, `"1"`} {
						canonical[g.field] = jsontext.Value(value)
						raw, _ := json.Marshal(canonical)
						want, wantErr := normalizer.NormalizeArguments(raw)
						other := jmap{}
						for k, v := range canonical {
							other[k] = v
						}
						delete(other, g.field)
						other[alias] = jsontext.Value(value)
						raw, _ = json.Marshal(other)
						got, err := normalizer.NormalizeArguments(raw)
						if (err == nil) != (wantErr == nil) || string(got) != string(want) {
							t.Fatalf("value %s: alias %s %v; canonical %s %v", value, got, err, want, wantErr)
						}
					}
					// E6: equal values still conflict, and conflicts have no effects.
					canonical, _ = jsonParseObject(jsontext.Value(g.base))
					canonical[alias] = canonical[g.field]
					raw, _ := json.Marshal(canonical)
					env := &sandbox.FakeEnvironment{}
					if _, err := call(t, tools, env, g.tool, string(raw)); err == nil || len(env.Operations()) != 0 {
						t.Fatal("conflict executed", err)
					}
				})
			}
		}
	}
}

func TestAliasesExecuteInBothPresets(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		t.Run(string(source), func(t *testing.T) {
			root := t.TempDir()
			env := testEnvironment(t, root)
			tools := presetTools(t, source, root)
			mustCall(t, tools, env, "write", `{"file_path":"file","contents":"one\ntwo\n"}`)
			mustCall(t, tools, env, "read", `{"filename":"file","start_line":1,"max_lines":2}`)
			mustCall(t, tools, env, "edit", `{"filePath":"file","edits":[{"old_string":"one","new_str":"ONE"},{"old_str":"two","new_string":""}]}`)
			assertEditContents(t, root, "ONE\n\n")
			fake := &sandbox.FakeEnvironment{Outputs: []sandbox.Output{{Stdout: "ok"}}}
			mustCall(t, tools, fake, "bash", `{"script":"true","timeoutSeconds":2}`)
			if ops := fake.Operations(); len(ops) != 1 || ops[0].TimeoutMS != 2000 || ops[0].Command != "true" {
				t.Fatal(ops)
			}
			mustCall(t, tools, env, "read", `{"files":[{"absolute_path":"file","line":1,"lines":2}]}`)
			// E8: stale and overlapping edits retain denial after normalization.
			writeFile(t, root, "file", "external\n")
			if _, err := call(t, tools, env, "edit", `{"file":"file","old":"external","new":"bad"}`); err == nil {
				t.Fatal("stale edit accepted")
			}
			mustCall(t, tools, env, "read", `{"file":"file"}`)
			if _, err := call(t, tools, env, "edit", `{"file":"file","edits":[{"old":"external","new":"x"},{"old":"ternal","new":"y"}]}`); err == nil {
				t.Fatal("overlap accepted")
			}
			assertEditContents(t, root, "external\n")
			if _, err := call(t, tools, env, "write", `{"file":"../../outside","data":"bad"}`); err == nil {
				t.Fatal("denied path accepted")
			}
			if _, err := call(t, tools, env, "bash", `{"cmd":"true","timeout_sec":2147484}`); err == nil {
				t.Fatal("excessive timeout accepted")
			}
			args := `{"files":[{"filename":"file","edits":[{"old":"external","new":"updated"}]}]}`
			_, err := call(t, tools, env, "edit", args)
			if source == agent.SourceSlim {
				if err == nil || !strings.Contains(err.Error(), "one path") {
					t.Fatal(err)
				}
			} else if err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestAliasDuplicateAndCompetingFields(t *testing.T) {
	cases := []struct{ tool, args string }{
		{"write", `{"file":"file","filename":"file","data":""}`},
		{"bash", `{"cmd":"true","script":"true"}`},
		{"write", `{"file":"file","file":"file","data":""}`},
		{"edit", `{"path":"file","edits":[{"old":"x","old":"x","new":""}]}`},
		{"edit", `{"files":[{"file":"a","path":"a","old":"x","new":""}]}`},
		{"read", `{"files":[{"file":"a","filename":"a"}]}`},
	}
	for i, c := range cases {
		t.Run(fmt.Sprint(i), func(t *testing.T) {
			for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
				env := &sandbox.FakeEnvironment{}
				tools := presetTools(t, source, t.TempDir())
				if _, err := call(t, tools, env, c.tool, c.args); err == nil || len(env.Operations()) != 0 {
					t.Fatal("ambiguous input reached execution", err)
				}
			}
		})
	}
}
