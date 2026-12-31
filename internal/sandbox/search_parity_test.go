//go:build unix

package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"math"
	"os"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

type found struct {
	Matching    string      `json:"matching"`
	Backend     string      `json:"backend"`
	Outcome     string      `json:"outcome"`
	StopReason  *string     `json:"stop_reason"`
	Truncated   bool        `json:"truncated"`
	Files       int         `json:"skipped_files"`
	Denied      int         `json:"skipped_denied"`
	Symlinks    int         `json:"skipped_symlinks"`
	Binary      int         `json:"skipped_binary"`
	Unreadable  int         `json:"skipped_unreadable"`
	Matches     []searchHit `json:"matches"`
	stdout      string
	outputTrunc bool
}

type searchHit struct {
	Path    string  `json:"path"`
	Line    *int    `json:"line"`
	Text    *string `json:"text"`
	Range   []int   `json:"range"`
	Context []struct {
		Line int `json:"line"`
	} `json:"context"`
}

func (f found) stop() string {
	if f.StopReason == nil {
		return ""
	}
	return *f.StopReason
}

func (f found) lines() (lines []int) {
	for _, hit := range f.Matches {
		lines = append(lines, *hit.Line)
	}
	return lines
}

func (f found) paths() (paths []string) {
	for _, hit := range f.Matches {
		paths = append(paths, hit.Path)
	}
	return paths
}

func query(text string) Operation {
	return Operation{Kind: OpSearch, Path: ".", Query: text, SearchKind: SearchText, Limit: 100}
}

func pattern(text string, insensitive bool) Operation {
	operation := query(text)
	operation.Regex, operation.CaseInsensitive = true, insensitive
	return operation
}

func find(t *testing.T, environment Environment, operation Operation) found {
	t.Helper()
	output, err := exec1(environment, operation)
	if err != nil {
		t.Fatal(operation.Query, err)
	}
	value := found{stdout: output.Stdout, outputTrunc: output.Truncated}
	if err := json.Unmarshal([]byte(output.Stdout), &value); err != nil {
		t.Fatal(err)
	}
	return value
}

func searchBox(t *testing.T, files map[string]string) (string, Environment) {
	t.Helper()
	root := t.TempDir()
	for name, content := range files {
		if index := strings.LastIndexByte(name, '/'); index >= 0 {
			folder(t, root+"/"+name[:index])
		}
		put(t, root+"/"+name, content)
	}
	return root, hostEnvironment(t, Profile{Workspace: root, AllowUnsandboxed: true})
}

func TestSearchModesAndLimits(t *testing.T) {
	files := map[string]string{}
	for _, directory := range []string{"src", "generated", "target", "node_modules", ".git", ".agent-work"} {
		files[directory+"/example.rs"] = "fn café() {}\n// café\n"
	}
	_, environment := searchBox(t, files)
	declarations := query("café")
	declarations.SearchKind, declarations.Exclude = SearchDeclarations, []string{"generated"}
	result := find(t, environment, declarations)
	if result.Backend != "builtin" || result.Matching != "declaration_prefix_heuristic" || result.outputTrunc ||
		len(result.Matches) != 1 || result.Matches[0].Path != "src/example.rs" || *result.Matches[0].Line != 1 {
		t.Error(result.stdout)
	}
	limited := query("café")
	limited.Limit = 1
	if result := find(t, environment, limited); len(result.Matches) != 1 || result.stop() != "result_limit" || !result.outputTrunc {
		t.Error(result.stdout)
	}
	names := query("example")
	names.SearchKind = SearchFiles
	if result := find(t, environment, names); len(result.Matches) != 2 || result.Matches[0].Line != nil {
		t.Error(result.stdout)
	}

	_, environment = searchBox(t, map[string]string{"text": strings.Repeat("needle\n", 350)})
	for limit, want := range map[int]int{300: 300, math.MaxInt: 350} {
		operation := query("needle")
		operation.Limit = limit
		result := find(t, environment, operation)
		truncated, reason := want == 300, ""
		if truncated {
			reason = "result_limit"
		}
		if len(result.Matches) != want || result.outputTrunc != truncated || result.stop() != reason || len(result.stdout) > 50*1024 {
			t.Error(limit, len(result.Matches), result.stop())
		}
	}
}

func TestSearchDeniesBadRequests(t *testing.T) {
	_, environment := searchBox(t, map[string]string{"file": "needle\n"})
	change := func(edit func(*Operation)) Operation {
		operation := query("needle")
		operation.Limit = 10
		edit(&operation)
		return operation
	}
	for index, operation := range []Operation{
		change(func(o *Operation) { o.Query = "" }),
		change(func(o *Operation) { o.Limit = 0 }),
		change(func(o *Operation) { o.Exclude = []string{"../escape"} }),
		change(func(o *Operation) { o.Queries = []string{""} }),
		change(func(o *Operation) { o.Queries = slices.Repeat([]string{"x"}, 17) }),
		change(func(o *Operation) { o.Regex, o.Query = true, "(" }),
		change(func(o *Operation) { o.Include = []string{"["} }),
		change(func(o *Operation) { o.Context = 21 }),
	} {
		if _, err := exec1(environment, operation); !errors.Is(err, ErrDenied) {
			t.Error(index, err)
		}
	}
	if _, err := exec1(environment, change(func(o *Operation) { o.Path = "missing" })); err == nil {
		t.Error("searched a missing path")
	}
	_, err := exec1(environment, pattern("secret_token(", false))
	if err == nil || !strings.Contains(err.Error(), "invalid search regex") || strings.Contains(err.Error(), "secret_token") {
		t.Error(err)
	}
	for _, text := range []string{strings.Repeat("a", 1025), "a{1000000}", "(a?){1000000}"} {
		if _, err := exec1(environment, pattern(text, false)); err == nil {
			t.Error("accepted", len(text))
		}
	}
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := environment.Execute(cancelled, query("x")); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	testutil.Check(t, environment.Shutdown())
	files := query("")
	files.SearchKind = SearchFiles
	if _, err := exec1(environment, files); err == nil {
		t.Error("searched after shutdown")
	}
}

func TestSearchLargeAndBinaryFiles(t *testing.T) {
	_, environment := searchBox(t, map[string]string{"binary": "needle\x00", "utf8": "\xff",
		"large": strings.Repeat("x", 1_048_577) + "\nneedle at the tail\n", "long": strings.Repeat("🦀", 501) + "needle"})
	if result := find(t, environment, query("absent")); result.Files != 2 || len(result.Matches) != 0 {
		t.Error(result.stdout)
	}
	result := find(t, environment, query("needle"))
	if result.stop() != "" || result.outputTrunc || !slices.Equal(result.paths(), []string{"large", "long"}) ||
		*result.Matches[0].Line != 2 || *result.Matches[0].Text != "needle at the tail" ||
		*result.Matches[1].Text != strings.Repeat("🦀", 500)+"... [truncated]" || len(result.stdout) > 50*1024 {
		t.Error(result.stdout)
	}

	files := map[string]string{}
	for index := range 17 {
		files[strconv.Itoa(index)] = strings.Repeat("x", 1_048_576-8) + "\nneedle\n"
	}
	_, environment = searchBox(t, files)
	result = find(t, environment, query("needle"))
	if result.stop() != "" || result.outputTrunc || result.Files != 0 || !slices.Equal(result.lines(), slices.Repeat([]int{2}, 17)) {
		t.Error(result.stdout)
	}

	all := query("")
	all.SearchKind, all.Limit = SearchFiles, 200
	_, environment = searchBox(t, map[string]string{strings.Repeat("child/", 65) + "file": "x"})
	if result := find(t, environment, all); result.stop() != "depth_limit" {
		t.Error(result.stdout)
	}
	root, environment := searchBox(t, nil)
	for index := range 20_001 {
		put(t, root+"/"+strconv.Itoa(index), "x")
	}
	if result := find(t, environment, all); result.stop() != "entry_limit" || !result.outputTrunc {
		t.Error(result.stop())
	}
}

func TestSearchDoesNotFollowLinks(t *testing.T) {
	root, environment := searchBox(t, nil)
	outside := t.TempDir()
	put(t, outside+"/secret", "needle")
	if err := os.Symlink(outside, root+"/escape"); err != nil {
		t.Fatal(err)
	}
	if err := syscall.Mkfifo(root+"/fifo", 0o600); err != nil {
		t.Fatal(err)
	}
	for _, operation := range []Operation{query("needle"), pattern("needle", false)} {
		if result := find(t, environment, operation); len(result.Matches) != 0 || result.Files != 2 || strings.Contains(result.stdout, root) {
			t.Error(result.stdout)
		}
	}
	escape := query("needle")
	escape.Path = "escape"
	if _, err := exec1(environment, escape); err == nil {
		t.Error("followed the link")
	}
}

func TestSearchLiteralRegexAndCase(t *testing.T) {
	_, environment := searchBox(t, map[string]string{"text": "a.*b\naxxb\n"})
	if result := find(t, environment, query("a.*b")); result.Matching != "literal_substring" || !slices.Equal(result.lines(), []int{1}) {
		t.Error(result.stdout)
	}
	_, environment = searchBox(t, map[string]string{"text.rs": "alpha one\nBeta two\nALPHA three\nomega alpha\n"})
	for _, c := range []struct {
		operation Operation
		lines     []int
	}{{pattern("^alpha", false), []int{1}}, {pattern("^alpha", true), []int{1, 3}}, {pattern("alpha$", false), []int{4}}} {
		if result := find(t, environment, c.operation); result.Matching != "regex_line" || !slices.Equal(result.lines(), c.lines) {
			t.Error(result.stdout)
		}
	}
	paths := pattern(`\.rs$`, false)
	paths.SearchKind = SearchFiles
	if result := find(t, environment, paths); result.Matching != "regex_path" || result.Matches[0].Path != "text.rs" {
		t.Error(result.stdout)
	}
	_, environment = searchBox(t, map[string]string{"text": "café one\nCAFÉ two\nİstanbul three\nplain four\n"})
	for text, lines := range map[string][]int{"CAFÉ": {1, 2}, "i\u0307": {3}} {
		operation := query(text)
		operation.CaseInsensitive = true
		if result := find(t, environment, operation); !slices.Equal(result.lines(), lines) {
			t.Error(text, result.stdout)
		}
	}
}

func TestSearchOutputIsBounded(t *testing.T) {
	wide := strings.Repeat(`"\`, 250)
	_, environment := searchBox(t, map[string]string{"long": strings.Repeat("🦀", 5000) + "needle" + strings.Repeat("y", 5000) + "\n",
		"wide": strings.Repeat(wide+" needle\n", 200)})
	literal := query("needle")
	literal.Limit = 1000
	for _, operation := range []Operation{literal, pattern("needle", false)} {
		result := find(t, environment, operation)
		if len(result.stdout) > 50*1024 || result.stop() != "output_limit" || !result.Truncated || !result.outputTrunc {
			t.Fatal(len(result.stdout), result.stop())
		}
		seen := map[string]bool{}
		for _, hit := range result.Matches {
			seen[hit.Path] = true
			want := wide + "... [truncated]"
			if hit.Path == "long" {
				want = strings.Repeat("🦀", 500) + "... [truncated]"
			}
			if *hit.Text != want {
				t.Error(hit.Path, *hit.Text)
			}
		}
		if !seen["long"] || !seen["wide"] {
			t.Error(seen)
		}
	}

	files := map[string]string{}
	for index := range 40 {
		files["many/file-"+strconv.Itoa(100+index)+".txt"] = strings.Repeat("a", 500) + "\n" + strings.Repeat("b", 200) +
			"needle" + strings.Repeat("c", 300) + "\n" + strings.Repeat("d", 500) + "\n"
	}
	_, environment = searchBox(t, files)
	context := query("needle")
	context.Context = 1
	result := find(t, environment, context)
	if len(result.stdout) > 50*1024 || !result.outputTrunc || result.stop() != "output_limit" || len(result.Matches) >= 40 ||
		!slices.Equal(result.Matches[0].Range, []int{1, 3}) {
		t.Error(len(result.stdout), result.stop(), len(result.Matches))
	}
	one := query("needle")
	one.Limit, one.FilesOnly = 1, true
	if result := find(t, environment, one); result.stop() != "result_limit" || len(result.Matches) != 1 ||
		result.Matches[0].Line != nil || !result.outputTrunc {
		t.Error(result.stdout)
	}
}

func TestSearchHonorsIgnoreFiles(t *testing.T) {
	files := map[string]string{".gitignore": "ignored.txt\n*.log\n", ".ignore": "ignore-tool.txt\n",
		".git/info/exclude": "info-excluded.txt\n", "sub/.gitignore": "*.log\n!keep.log\nlocal.txt\n"}
	for _, path := range []string{"ignored.txt", "ignore-tool.txt", "info-excluded.txt", "keep.log", "visible.txt",
		".hidden.txt", "sub/drop.log", "sub/keep.log", "sub/local.txt", "sub/visible.txt", "target/secret.txt"} {
		files[path] = "needle\n"
	}
	_, environment := searchBox(t, files)
	result := find(t, environment, query("needle"))
	if result.stop() != "" || !slices.Equal(result.paths(), []string{".hidden.txt", "sub/keep.log", "sub/visible.txt", "visible.txt"}) {
		t.Error(result.stdout)
	}
	// The rules also apply without a .git directory.
	_, environment = searchBox(t, map[string]string{".gitignore": "ignored.txt\n", "ignored.txt": "needle\n", "visible.txt": "needle\n"})
	if result := find(t, environment, query("needle")); !slices.Equal(result.paths(), []string{"visible.txt"}) {
		t.Error(result.stdout)
	}
}

func TestSearchPatternsGlobsAndContext(t *testing.T) {
	_, environment := searchBox(t, map[string]string{"src/main.rs": "alpha café\nbeta ALPHA\nboth alpha café\ntail\n",
		"src/skip.rs": "alpha skip\n", "src/nested/deep.rs": "café deep\nalpha deep\n", "generated/out.rs": "alpha generated\n"})
	operation := query("")
	operation.Queries, operation.Context = []string{"alpha", "café"}, 1
	operation.Include, operation.Exclude = []string{"src/**/*.rs"}, []string{"**/skip.rs"}
	result := find(t, environment, operation)
	if result.Outcome != "matches" || len(result.Matches) != 4 {
		t.Fatal(result.stdout)
	}
	for _, hit := range result.Matches {
		if !strings.HasPrefix(hit.Path, "src/") || hit.Path == "src/skip.rs" {
			t.Error(hit.Path)
		}
		if *hit.Line == 3 && (!slices.Equal(hit.Range, []int{2, 4}) || len(hit.Context) != 2 || hit.Context[0].Line != 2 || hit.Context[1].Line != 4) {
			t.Error(result.stdout)
		}
	}
	folded := query("")
	folded.Path, folded.Queries, folded.CaseInsensitive = "src", []string{"ALPHA", "CAFÉ"}, true
	lines := find(t, environment, folded).lines()
	slices.Sort(lines)
	if !slices.Equal(lines, []int{1, 1, 1, 2, 2, 3}) {
		t.Error(lines)
	}
	both := pattern("", false)
	both.Queries, both.Include = []string{`^beta\b`, `café$`}, []string{"*.rs"}
	if result := find(t, environment, both); !slices.Equal(result.lines(), []int{1, 2, 3}) {
		t.Error(result.stdout)
	}
	only := query("alpha")
	only.Context, only.FilesOnly = 2, true
	result = find(t, environment, only)
	if result.Outcome != "matches" || len(result.Matches) != 4 {
		t.Error(result.stdout)
	}
	for _, hit := range result.Matches {
		if hit.Line != nil || hit.Text != nil || hit.Context != nil {
			t.Error(result.stdout)
		}
	}
	if result := find(t, environment, query("definitely-absent")); result.Outcome != "no_match" || len(result.Matches) != 0 || result.Truncated {
		t.Error(result.stdout)
	}
}

func TestSearchCountsSkippedFiles(t *testing.T) {
	root, environment := searchBox(t, map[string]string{"good.txt": "needle good\n", "binary.dat": "needle\x00", "invalid.txt": "\xff",
		".env": "needle secret\n", "unreadable.txt": "needle unreadable\n", "target/hidden.txt": "needle target\n"})
	outside := t.TempDir()
	put(t, outside+"/outside.txt", "needle outside\n")
	if err := os.Symlink(outside+"/outside.txt", root+"/link.txt"); err != nil {
		t.Fatal(err)
	}
	testutil.Check(t, os.Chmod(root+"/unreadable.txt", 0))
	_, openErr := os.ReadFile(root + "/unreadable.txt")
	result := find(t, environment, query("needle"))
	unreadable := 0
	if openErr != nil {
		unreadable = 1
	}
	if result.Outcome != "matches" || result.Denied != 1 || result.Symlinks != 1 || result.Binary != 2 ||
		result.Unreadable != unreadable || result.Files != 4+unreadable ||
		openErr != nil && !slices.Equal(result.paths(), []string{"good.txt"}) ||
		strings.Contains(result.stdout, "secret") || strings.Contains(result.stdout, "outside") || strings.Contains(result.stdout, "hidden") {
		t.Error(result.stdout)
	}
}

func TestSearchInBubblewrap(t *testing.T) {
	if _, err := systemProgram("bwrap"); err != nil {
		t.Skip(err)
	}
	root, reference := t.TempDir(), t.TempDir()
	put(t, root+"/code.rs", "fn needle() {}\n")
	put(t, root+"/.env", "needle secret")
	put(t, reference+"/reference.rs", "needle reference")
	environment := create(t, "bubblewrap", Profile{Workspace: root, ReadOnlyRoots: []string{reference}})
	if result := find(t, environment, query("needle")); len(result.Matches) != 1 || strings.Contains(result.stdout, "secret") {
		t.Error(result.stdout)
	}
	operation := query("needle")
	operation.Path = reference
	if result := find(t, environment, operation); !strings.Contains(result.stdout, "reference.rs") {
		t.Error(result.stdout)
	}
}
