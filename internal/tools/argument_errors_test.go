package tools

import (
	"encoding/json/jsontext"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestCoreArgumentRepairs(t *testing.T) {
	cases := []struct{ name, tool, args, detail string }{
		{"E1_read_missing", "read", `{}`, "path"},
		{"E1_bash_missing", "bash", `{}`, "command"},
		{"E1_write_missing", "write", `{}`, "path"},
		{"E1_edit_missing", "edit", `{}`, "path"},
		{"E1_non_object", "read", `[]`, "must be an object"},
		{"E1_empty_command", "bash", `{"command":""}`, "must not be empty"},
		{"E3_null", "write", `{"path":"file","content":null}`, "expected a string"},
		{"E3_false", "read", `{"path":false}`, "string path"},
		{"E3_zero", "read", `{"path":"file","offset":0}`, "positive whole number"},
		{"E3_fraction", "bash", `{"command":"true","timeout":1.5}`, "whole seconds"},
		{"E3_overflow", "bash", `{"command":"true","timeout":18446744073709551615}`, "supported range"},
		{"E3_wrong_array", "edit", `{"path":"file","edits":false}`, "array"},
		{"E3_single_type", "edit", `{"path":"file","old_text":false,"new_text":""}`, "old_text"},
		{"E4_conflict", "bash", `{"command":"true","timeout":1,"timeout_ms":1000}`, "not both"},
		{"E4_edit_conflict", "edit", `{"path":"file","edits":[{"oldText":"one","old_text":"one","newText":""}]}`, "both oldText and old_text"},
		{"E4_unknown", "write", `{"path":"file","content":"secret-sentinel","extra":"secret-sentinel"}`, "unknown field"},
		{"E4_duplicate", "write", `{"path":"file","path":"other","content":"secret-sentinel"}`, "duplicate keys"},
		{"E4_read_nested", "read", `{"files":[{"path":"file"},{"path":false}]}`, "files[1]"},
		{"E4_edit_nested", "edit", `{"files":[{"path":"file","edits":[{"oldText":"one","newText":false}]}]}`, "files[0]"},
		{"E4_edit_entry", "edit", `{"path":"file","edits":[{"oldText":"one"}]}`, "edits[0]"},
		{"E6_large_key", "write", `{"path":"file","content":"secret-sentinel","` + strings.Repeat("secret-sentinel", 10000) + `":true}`, "unknown field"},
		{"E6_control_key", "edit", `{"path":"file","edits":[{"oldText":"one","newText":"","\u001b[31msecret-sentinel":"x"}]}`, "edits[0]"},
	}
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		tools := presetTools(t, source, t.TempDir())
		for _, c := range cases {
			t.Run(string(source)+"/"+c.name, func(t *testing.T) {
				env := &sandbox.FakeEnvironment{}
				_, err := call(t, tools, env, c.tool, c.args)
				if err == nil {
					t.Fatal("invalid call accepted")
				}
				for _, want := range []string{c.detail, "Required:", "Example (shape only):"} {
					if !strings.Contains(err.Error(), want) {
						t.Errorf("missing %q: %v", want, err)
					}
				}
				if len(err.Error()) > 1600 || strings.Contains(err.Error(), "secret-sentinel") || strings.Contains(err.Error(), "\x1b") {
					t.Fatal("unbounded or sensitive diagnostic")
				}
				if len(env.Operations()) != 0 {
					t.Fatal("argument error reached execution")
				}
				// E7: preparation and execution use the same canonical validator.
				_, preflight := prepareArguments(c.tool, jsontext.Value(c.args))
				if preflight == nil || preflight.Error() != err.Error() {
					t.Fatal("preparation/execution disagreement", preflight, err)
				}
			})
		}
	}
}

func TestArgumentRepairsPreserveEmptyStringsAndRuntimeDenials(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		t.Run(string(source), func(t *testing.T) {
			root := t.TempDir()
			env := testEnvironment(t, root)
			tools := presetTools(t, source, root)
			// E2: empty content and deletion text are valid.
			mustCall(t, tools, env, "write", `{"path":"empty","content":""}`)
			writeFile(t, root, "file", "one\n")
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			mustCall(t, tools, env, "edit", `{"path":"file","edits":[{"oldText":"one","newText":""}]}`)
			assertEditContents(t, root, "\n")
			// E5: runtime denials must not look like argument repairs.
			_, err := call(t, tools, env, "write", `{"path":"../../outside","content":""}`)
			if err == nil || strings.Contains(err.Error(), "Example (shape only)") {
				t.Fatal(err)
			}
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			writeFile(t, root, "file", "external\n")
			_, err = call(t, tools, env, "edit", `{"path":"file","edits":[{"oldText":"external","newText":"changed"}]}`)
			if err == nil || strings.Contains(err.Error(), "Example (shape only)") {
				t.Fatal(err)
			}
			assertEditContents(t, root, "external\n")
		})
	}
}
