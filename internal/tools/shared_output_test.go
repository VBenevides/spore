package tools

import (
	"context"
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func TestDefaultOutputSharedEditCases(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		t.Run(string(source), func(t *testing.T) {
			root := t.TempDir()
			writeFile(t, root, "file", "one\ntwo\nthree\n")
			env := testEnvironment(t, root)
			tools := slimTools(t, agent.Composition{Preset: source}, root)
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			text := mustCall(t, tools, env, "edit", `{"path":"file","edits":[{"oldText":"one","newText":"ONE"},{"oldText":"two","newText":"TWO"}]}`)
			if !strings.Contains(text, "Changed-Range:") || !strings.Contains(text, "ONE") || !strings.Contains(text, "TWO") || !strings.Contains(text, "Version:") || readFile(t, root, "file") != "ONE\nTWO\nthree\n" {
				t.Fatal(text)
			}
			// A displayed changed line permits a follow-up edit without another read.
			text = mustCall(t, tools, env, "edit", `{"path":"file","edits":[{"oldText":"ONE","newText":"again"}]}`)
			if !strings.Contains(text, "again") || readFile(t, root, "file") != "again\nTWO\nthree\n" {
				t.Fatal(text)
			}
			writeFile(t, root, "file", "external\nTWO\nthree\n")
			if _, err := call(t, tools, env, "edit", `{"path":"file","oldText":"again","newText":"bad"}`); err == nil {
				t.Fatal("stale edit passed")
			}
			writeFile(t, root, "file", "same same\n")
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			if _, err := call(t, tools, env, "edit", `{"path":"file","oldText":"same","newText":"bad"}`); err == nil {
				t.Fatal("ambiguous edit passed")
			}
			writeFile(t, root, "file", "")
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			mustCall(t, tools, env, "edit", `{"path":"file","oldText":"","newText":"filled"}`)
			if readFile(t, root, "file") != "filled" {
				t.Fatal("empty file fill failed")
			}
			var edit agent.Tool
			for _, tool := range tools {
				if tool.Definition().Name == "edit" {
					edit = tool
				}
			}
			ctx, cancel := context.WithCancel(t.Context())
			cancel()
			if _, err := edit.Execute(ctx, []byte(`{"path":"file","oldText":"filled","newText":"bad"}`), env); err == nil || readFile(t, root, "file") != "filled" {
				t.Fatal("canceled edit changed file", err)
			}
		})
	}
}

func TestDefaultOutputHiddenPreviewReceipts(t *testing.T) {
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		t.Run(string(source), func(t *testing.T) {
			root := t.TempDir()
			writeFile(t, root, "file", "one\ntwo\nthree\n")
			env := testEnvironment(t, root)
			tools := slimTools(t, agent.Composition{Preset: source}, root)
			mustCall(t, tools, env, "read", `{"path":"file"}`)
			hidden := strings.Repeat("new line "+strings.Repeat("x", 80)+"\n", 400) + "HIDDEN_MARKER"
			text := mustCall(t, tools, env, "edit", fmt.Sprintf(`{"path":"file","oldText":"two","newText":%s}`, jsonString(hidden)))
			if len(text) > 65536 || strings.Contains(text, "HIDDEN_MARKER") {
				t.Fatal("unbounded preview", len(text))
			}
			if _, err := call(t, tools, env, "edit", `{"path":"file","oldText":"HIDDEN_MARKER","newText":"bad"}`); err == nil {
				t.Fatal("hidden preview authorized edit")
			}
			mustCall(t, tools, env, "edit", `{"path":"file","oldText":"three","newText":"THREE"}`)
		})
	}
}

func TestExplicitLegacyOutputRetainsFormat(t *testing.T) {
	legacy := agent.SourceSlim
	for _, source := range []agent.Source{agent.SourceRegular, agent.SourceSlim} {
		root := t.TempDir()
		env := testEnvironment(t, root)
		tools := slimTools(t, agent.Composition{Preset: source, ToolOutput: &legacy}, root)
		reply := mustCall(t, tools, env, "write", `{"path":"file","content":"one\n"}`)
		if strings.Contains(reply, "Changed-Range:") {
			t.Fatal("legacy write gained preview", reply)
		}
		mustCall(t, tools, env, "read", `{"path":"file"}`)
		mustCall(t, tools, env, "edit", `{"path":"file","oldText":"one","newText":"ONE"}`)
		if readFile(t, root, "file") != "ONE\n" {
			t.Fatal("legacy edit failed")
		}
	}
}
