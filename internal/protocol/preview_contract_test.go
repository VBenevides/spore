package protocol

import (
	"encoding/json/jsontext"
	"fmt"
	"slices"
	"strings"
	"testing"
)

func TestDelegateAndReadablePreviewContract(t *testing.T) {
	for raw, want := range map[string]string{
		`{"action":"spawn","task":"Read a file\nmore"}`: "delegate spawn · running\n    Read a file\n    more",
		`{"action":"wait"}`:                             "delegate wait · running",
		`{"action":"discard","id":"agent-2"}`:           "delegate discard agent-2 · running",
	} {
		if got := DelegateCall(jsontext.Value(raw)); got != want {
			t.Error(got, want)
		}
	}
	for raw, want := range map[string]string{
		`{"id":"agent-1","status":"running"}`: "agent-1 running",
		`{"events":[{"id":"agent-1","status":"completed","started":10,"finished":24,"output":"Result line\nrest","error":null}]}`: "● agent-1 completed · 14s\n    Result line\n    rest",
		`{"discarded":true,"id":"agent-1"}`: "discarded agent-1",
	} {
		if got, ok := DelegateResult(raw); !ok || got != want {
			t.Error(got, want, ok)
		}
	}
	applied, ok := DelegateResult(`{"applied":true,"id":"agent-1","changes":[{"kind":"modified","path":"a.rs"}]}`)
	if !ok || !strings.Contains(applied, "1 changed path(s) · applied") || !strings.Contains(applied, "modified a.rs") {
		t.Error(applied, ok)
	}
	if _, ok := DelegateResult("not json"); ok {
		t.Error("accepted invalid delegate result")
	}
	loaded, ok := ReadableOutput("discover_tools", `{"name":"delegate","description":"Bounded isolated agents.","parameters":{"type":"object","properties":{"action":{"enum":["spawn","wait"]},"task":{"type":"string"}},"required":["action"]}}`)
	if !ok || !strings.HasPrefix(loaded, "delegate\n    Bounded isolated agents.") ||
		!strings.Contains(loaded, "        action: any (spawn|wait) required") || !strings.Contains(loaded, "        task: string") {
		t.Error(loaded, ok)
	}
	for _, c := range []struct{ tool, raw, want string }{
		{"discover_tools", `{"results":[{"name":"delegate","description":"Bounded agents","loaded":true}],"limit":20,"catalog_scope":"current session only"}`, "1 matching tool(s) · current session only\ndelegate · loaded\n    Bounded agents"},
		{"jobs", `{"jobs":[{"id":"j1","status":"running"}]}`, "jobs\n    -\n        id: j1\n        status: running"},
	} {
		if got, ok := ReadableOutput(c.tool, c.raw); !ok || got != c.want {
			t.Error(got, c.want, ok)
		}
	}
	for _, c := range []struct{ tool, raw string }{{"bash", `{"a":1}`}, {"jobs", "not json"}} {
		if _, ok := ReadableOutput(c.tool, c.raw); ok {
			t.Error("rendered unsupported result", c)
		}
	}
}

func TestMatchRangesAndPreviewNumberingContract(t *testing.T) {
	for raw, want := range map[string][]Range{
		"file edited with verified version and read range\nMatch-Range: 56-56":     {{56, 56}},
		"file edited with verified version and read range\nMatch-Ranges: 3-4, 9-9": {{3, 4}, {9, 9}},
	} {
		if got, ok := MatchRanges(raw); !ok || !slices.Equal(got, want) {
			t.Error(got, want, ok)
		}
	}
	for _, raw := range []string{"edited src/main.rs", "Match-Range: 0-1", "Match-Range: 3-2"} {
		if _, ok := MatchRanges(raw); ok {
			t.Error("accepted", raw)
		}
	}
	for _, c := range []struct {
		preview, want string
		ranges        []Range
	}{
		{"edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n shared\n-old\n+new\n end\n… edit preview truncated",
			"edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n 4: shared\n-5: old\n+5: new\n 6: end\n… edit preview truncated", []Range{{4, 6}}},
		{"edit p · completed\n@@ edit 1 @@\n alpha\n-beta\n+gamma\n@@ edit 2 @@\n-delta\n+epsilon\n+zeta",
			"edit p · completed\n@@ edit 1 @@\n 5: alpha\n-6: beta\n+6: gamma\n@@ edit 2 @@\n-20: delta\n+20: epsilon\n+21: zeta", []Range{{5, 6}, {20, 20}}},
		{"edit p · completed\n--- p\n+++ p\n-old\n+new", "edit p · completed\n--- p\n+++ p\n-old\n+new", []Range{{1, 1}, {2, 2}}},
	} {
		if got := NumberPreview(c.preview, c.ranges); got != c.want {
			t.Error(got, c.want)
		}
	}
}

func TestDiffKeepsContextAndBoundsFragments(t *testing.T) {
	for _, c := range []struct {
		old, new string
		want     []string
	}{
		{"shared\nold line\nend", "shared\nnew line\nend", []string{" shared", "-old line", "+new line", " end"}},
		{"first\nlast", "first\ninserted\nlast", []string{" first", "+inserted", " last"}},
		{"first\nremoved\nlast", "first\nlast", []string{" first", "-removed", " last"}},
		{"", "one\ntwo", []string{"+one", "+two"}}, {"one\ntwo", "", []string{"-one", "-two"}},
	} {
		got, truncated := diffLines(c.old, c.new, maxPreviewLines)
		if truncated || !slices.Equal(got, c.want) {
			t.Error(got, c.want, truncated)
		}
	}
	var old, new []string
	for i := range 50 {
		old = append(old, fmt.Sprintf("old %d", i))
	}
	for i := range 1000 {
		new = append(new, fmt.Sprintf("new %d", i))
	}
	got, truncated := diffLines(strings.Join(old, "\n"), strings.Join(new, "\n"), maxPreviewLines)
	if !truncated || len(got) != maxPreviewLines {
		t.Fatal(len(got), truncated)
	}
	for i, line := range got {
		prefix := "+"
		if i < 50 {
			prefix = "-"
		}
		if !strings.HasPrefix(line, prefix) {
			t.Error(i, line)
		}
	}
}
