package harness

import (
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// checkEnvironment reads workspace files and lets the content of source.txt
// decide the outcome of a check.
type checkEnvironment struct {
	sandbox.FakeEnvironment
	workspace string
	batches   atomic.Int32
}

func (e *checkEnvironment) Execute(ctx context.Context, operation sandbox.Operation) (sandbox.Output, error) {
	switch operation.Kind {
	case sandbox.OpReadBatch:
		e.batches.Add(1)
		entries := []sandbox.ReadBatchEntry{}
		for _, request := range operation.Requests {
			data, err := os.ReadFile(e.workspace + "/" + request.Path)
			if err != nil {
				entries = append(entries, sandbox.ReadBatchEntry{Error: "unreadable", Denied: true})
				continue
			}
			entries = append(entries, sandbox.ReadBatchEntry{Hash: shortDigest(data)})
		}
		return sandbox.Output{Stdout: string(mustJSON(entries))}, nil
	case sandbox.OpManagedShell:
		source, _ := os.ReadFile(e.workspace + "/source.txt")
		kind, _, _ := strings.Cut(string(source), " ")
		switch kind {
		case "good", "good2":
			return sandbox.Output{Stdout: "passed"}, nil
		case "bad":
			return sandbox.Output{ExitCode: 1, Stdout: string(source)}, nil
		case "killed":
			return sandbox.Output{ExitCode: 130}, nil
		case "usage":
			return sandbox.Output{ExitCode: 125}, nil
		case "timeout":
			return sandbox.Output{ExitCode: 124}, nil
		case "deadline":
			return sandbox.Output{ExitCode: 124, Stderr: "command deadline exceeded"}, nil
		case "long":
			return sandbox.Output{ExitCode: 1, Truncated: true}, nil
		}
		<-ctx.Done()
		return sandbox.Output{}, sandbox.ErrCancelled
	}
	return sandbox.Output{}, errors.New("unexpected operation")
}

type writeTool struct {
	workspace string
	err       error
}

func (writeTool) Definition() models.ToolDefinition { return models.ToolDefinition{Name: "edit"} }
func (writeTool) ReadOnly() bool                    { return false }
func (writeTool) PromptSnippet() string             { return "edits" }
func (w writeTool) Execute(_ context.Context, data jsontext.Value, _ sandbox.Environment) (string, error) {
	text, _ := stringMember(members(data), "text")
	if err := os.WriteFile(w.workspace+"/source.txt", []byte(text), 0o600); err != nil {
		return "", err
	}
	return "written", w.err
}

func checkFixture(t *testing.T, source string) (*Checks, *checkEnvironment, string) {
	t.Helper()
	workspace := t.TempDir()
	commands := []byte(`{"checks":{"unit":{"program":"/bin/unit","arguments":["a'b"]}}}`)
	must(t, os.MkdirAll(workspace+"/.spore", 0o700))
	must(t, os.WriteFile(workspace+"/.spore/commands.json", commands, 0o600))
	must(t, os.WriteFile(workspace+"/source.txt", []byte(source), 0o600))
	config := &Config{Workspace: workspace, Mode: policy.ModeExec, Tools: []string{"checks", "jobs", "bash"},
		BackgroundChecks: map[string]BackgroundCheck{"unit": {Configuration: ".spore/commands.json", Command: "unit",
			Inputs: []string{"source.txt"}, TimeoutMS: 1000}},
		ProjectTrust: []trust.Approval{{ProjectRoot: workspace, Configuration: ".spore/commands.json",
			SHA256: fmt.Sprintf("%x", sha256.Sum256(commands))}}}
	environment := &checkEnvironment{workspace: workspace}
	jobs := openTestJobs(t, t.TempDir(), environment)
	return NewChecks(config, jobs), environment, workspace
}

func runCheck(t *testing.T, checks *Checks, environment sandbox.Environment, arguments string) map[string]jsontext.Value {
	t.Helper()
	out, err := checks.Execute(context.Background(), jsontext.Value(arguments), environment)
	if err != nil {
		t.Fatal(arguments, err)
	}
	return members(jsontext.Value(out))
}

func checkStatus(t *testing.T, checks *Checks, environment sandbox.Environment) map[string]jsontext.Value {
	t.Helper()
	jobs, err := checks.jobs.List("session")
	if err != nil {
		t.Fatal(err)
	}
	for _, job := range jobs {
		if _, err := checks.jobs.Wait(context.Background(), "session", job.ID, 10_000); err != nil {
			t.Fatal(err)
		}
	}
	return runCheck(t, checks, environment, `{"action":"status","name":"unit"}`)
}

func TestChecksClassifyAgainstTheBaseline(t *testing.T) {
	for _, c := range []struct{ before, after, classification, problem string }{
		{"good", "bad new", `"new_failure"`, ""},
		{"bad x", "bad y", `"changed_failure"`, ""},
		{"bad same", "bad same", `"existing_failure"`, ""},
		{"good", "good2", `"clean"`, ""},
		{"bad x", "good", `"clean"`, ""},
		{"usage", "bad x", `"unclassified"`, "exit code 125"},
		{"timeout", "bad x", `"unclassified"`, "exit code 124"},
		{"deadline", "bad x", `"unclassified"`, "status TimedOut"},
		{"long", "bad x", `"unclassified"`, "truncated"},
		{"good", "timeout", `"unclassified"`, ""},
	} {
		checks, environment, workspace := checkFixture(t, c.before)
		runCheck(t, checks, environment, `{"action":"run","name":"unit"}`)
		checkStatus(t, checks, environment)
		must(t, os.WriteFile(workspace+"/source.txt", []byte(c.after), 0o600))
		if c.before != c.after {
			if stale := runCheck(t, checks, environment, `{"action":"status","name":"unit"}`); string(stale["stale"]) != "true" {
				t.Fatal(c, stale)
			}
			runCheck(t, checks, environment, `{"action":"run","name":"unit"}`)
		}
		report := checkStatus(t, checks, environment)
		problem, _ := stringMember(report, "baseline_problem")
		if string(report["classification"]) != c.classification || !strings.Contains(problem, c.problem) ||
			(c.problem == "") != (problem == "") {
			t.Fatal(c, string(mustJSON(report)))
		}
	}
}

func TestChecksAfterEdit(t *testing.T) {
	checks, environment, workspace := checkFixture(t, "good")
	tool := writeTool{workspace: workspace}
	wrapped := checks.Wrap([]agent.Tool{tool})[0]
	if agent.ToolDescription(wrapped) != agent.ToolDescription(tool) {
		t.Fatal("lost the snippet")
	}
	ctx := context.Background()
	edit := func(tool agent.Tool, arguments string) (string, error) {
		return tool.Execute(ctx, jsontext.Value(arguments), environment)
	}
	// An unrelated path starts nothing.
	out, err := edit(wrapped, `{"path":"other.txt","text":"good"}`)
	if err != nil || out != "written" {
		t.Fatal(out, err)
	}
	out, err = edit(wrapped, `{"path":"./source.txt","text":"wait"}`)
	if err != nil || !strings.HasPrefix(out, "written\n[background-checks]\n") || !strings.Contains(out, `"scheduled"`) {
		t.Fatal(out, err)
	}
	first, _ := checks.jobs.List("session")
	// A newer edit cancels the obsolete run.
	if _, err := edit(wrapped, `{"files":[{"path":"`+workspace+`/source.txt"}],"text":"wait 2"}`); err != nil {
		t.Fatal(err)
	}
	var obsolete protocol.JobSummary
	for _, job := range first {
		if strings.HasPrefix(job.ID, "check-") {
			obsolete = settle(t, checks.jobs, job.ID)
		}
	}
	if obsolete.Status != protocol.JobCancelled {
		t.Fatal(obsolete)
	}
	// A cancelled wait does not mutate.
	checks.gate <- struct{}{}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := wrapped.Execute(cancelled, jsontext.Value(`{"path":"source.txt","text":"no"}`), environment); err != sandbox.ErrCancelled {
		t.Fatal(err)
	}
	<-checks.gate
	if data, _ := os.ReadFile(workspace + "/source.txt"); string(data) != "wait 2" {
		t.Fatal(string(data))
	}
	// A failed single edit keeps its error. A failed batch still starts checks.
	failing := checks.Wrap([]agent.Tool{writeTool{workspace, errors.New("partial")}})[0]
	count := func() int { jobs, _ := checks.jobs.List("session"); return len(jobs) }
	before := count()
	if _, err := edit(failing, `{"path":"source.txt","text":"bad 1"}`); err == nil || count() != before {
		t.Fatal(err, count())
	}
	if _, err := edit(failing, `{"path":"source.txt","files":[],"text":"bad 2"}`); err == nil || count() != before+1 {
		t.Fatal(err, count())
	}
	// An untrusted command does not relabel a successful write.
	checks.config.ProjectTrust = nil
	out, err = edit(wrapped, `{"path":"source.txt","text":"good"}`)
	if err != nil || !strings.Contains(out, `"write_succeeded":true`) || !strings.Contains(out, "check_unavailable") {
		t.Fatal(out, err)
	}
}

func TestChecksRefusals(t *testing.T) {
	checks, environment, _ := checkFixture(t, "good")
	for arguments, part := range map[string]string{
		`{"action":"run"}`:                 "requires name",
		`{"action":"run","name":"nope"}`:   "unknown configured check",
		`{"action":"detect","name":"x"}`:   "does not take a name",
		`{"action":"stop"}`:                "unknown check action",
		`{"action":"detect","extra":true}`: "extra",
	} {
		_, err := checks.Execute(context.Background(), jsontext.Value(arguments), environment)
		refused(t, err, part)
	}
	checks.config.Mode = policy.ModePlan
	for _, arguments := range []string{`{"action":"run","name":"unit"}`, `{"action":"detect"}`} {
		if _, err := checks.Execute(context.Background(), jsontext.Value(arguments), environment); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal(arguments, err)
		}
	}
	if environment.batches.Load() != 0 {
		t.Fatal("a refused call read files")
	}
}

func project(t *testing.T, files map[string]string) string {
	t.Helper()
	root := t.TempDir()
	for name, content := range files {
		if at := strings.LastIndexByte(name, '/'); at >= 0 {
			must(t, os.MkdirAll(root+"/"+name[:at], 0o700))
		}
		if err := os.WriteFile(root+"/"+name, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func checkNames(d detection) (names []string) {
	for _, check := range d.Checkers {
		names = append(names, check.Name)
	}
	return names
}

func TestDetectWorkspace(t *testing.T) {
	manifest := `{"scripts":{"test":"echo injected","build":"b","typecheck":" ","lint":"x"}}`
	root := project(t, map[string]string{"Cargo.toml": "", "src/main.rs": "", "target/x.rs": "", ".git/y.rs": "",
		"package.json": manifest, "package-lock.json": "", "tsconfig.json": "", "tests/a.py": "", "pyproject.toml": "",
		"go.mod": "", "pom.xml": "", "build.gradle.kts": "", "Gemfile": "", "App.CSPROJ": ""})
	approval := []trust.Approval{{ProjectRoot: root, Configuration: "package.json", SHA256: fmt.Sprintf("%x", sha256.Sum256([]byte(manifest)))}}
	all := func(string) bool { return true }

	got := detectWorkspace(root, approval, false, all)
	if !slices.Equal(got.Languages, []string{"rust", "node", "typescript", "python", "go", "java", "kotlin", "ruby", "dotnet"}) ||
		got.Selection != "detected" || !slices.Equal(checkNames(got), []string{"rust-test", "rust-clippy", "node-test", "node-build"}) {
		t.Fatalf("%+v", got)
	}
	if got.Checkers[2].Command != "'npm' 'run' 'test'" || !slices.Equal(got.Checkers[0].inputs, []string{"Cargo.toml", "src/main.rs"}) {
		t.Fatalf("%+v", got.Checkers)
	}
	untrusted := detectWorkspace(root, nil, false, all)
	if !slices.Equal(checkNames(untrusted), []string{"rust-test", "rust-clippy", "python-test", "go-test"}) ||
		!strings.Contains(strings.Join(untrusted.Skipped, "\n"), "untrusted") {
		t.Fatalf("%+v", untrusted)
	}
	missing := detectWorkspace(root, approval, false, func(string) bool { return false })
	for _, part := range []string{"cargo", "npm", "pytest", "go not found"} {
		if len(missing.Checkers) != 0 || !strings.Contains(strings.Join(missing.Skipped, "\n"), part) {
			t.Fatalf("%+v", missing)
		}
	}
	explicit := detectWorkspace(root, approval, true, all)
	if explicit.Selection != "explicit" || len(explicit.Checkers) != 0 {
		t.Fatalf("%+v", explicit)
	}
	must(t, os.WriteFile(root+"/yarn.lock", nil, 0o600))
	ambiguous := detectWorkspace(root, approval, false, all)
	if !strings.Contains(strings.Join(ambiguous.Skipped, "\n"), "ambiguous") {
		t.Fatalf("%+v", ambiguous)
	}

	// Markers and sources cannot leave the workspace through a symlink.
	linked := project(t, map[string]string{"go.mod": ""})
	must(t, os.Symlink(root+"/Cargo.toml", linked+"/Cargo.toml"))
	must(t, os.Symlink(root+"/src", linked+"/src"))
	got = detectWorkspace(linked, nil, false, all)
	if !slices.Equal(got.Languages, []string{"go"}) || !slices.Equal(got.Checkers[0].inputs, []string{"go.mod"}) {
		t.Fatalf("%+v", got)
	}
	many := map[string]string{"go.mod": ""}
	for i := range 100 {
		many[fmt.Sprintf("p/f%03d.go", i)] = ""
	}
	inputs := languageInputs(project(t, many), "go")
	if len(inputs) != autoInputLimit || inputs[0] != "go.mod" || !slices.IsSorted(inputs) {
		t.Fatal(inputs)
	}
}

func TestDetectedChecksRunOnlyByName(t *testing.T) {
	checks, environment, workspace := checkFixture(t, "good")
	checks.config.BackgroundChecks, checks.tools = nil, func(string) bool { return true }
	for i := range 64 {
		must(t, os.WriteFile(fmt.Sprintf("%s/f%02d.go", workspace, i), []byte("package x"), 0o600))
	}
	must(t, os.WriteFile(workspace+"/go.mod", nil, 0o600))
	report := runCheck(t, checks, environment, `{"action":"status"}`)
	if string(report["selection"]) != `"detected"` || environment.batches.Load() != 0 {
		t.Fatal(string(mustJSON(report)))
	}
	if jobs, _ := checks.jobs.List("session"); len(jobs) != 0 {
		t.Fatal("detection started a job")
	}
	_, err := checks.Execute(context.Background(), jsontext.Value(`{"action":"run","name":"x"}`), environment)
	refused(t, err, "unknown detected check; available: go-test")
	job := runCheck(t, checks, environment, `{"action":"run","name":"go-test"}`)
	var id string
	if json.Unmarshal(job["id"], &id) != nil || !strings.Contains(id, "go-test-") || environment.batches.Load() != 2 {
		t.Fatal(string(mustJSON(job)), environment.batches.Load())
	}
}

func TestChecksThroughTheEditHook(t *testing.T) {
	for _, c := range []struct{ before, after, classification string }{
		{"good", "bad x", `"new_failure"`},
		{"bad same", "bad same", `"existing_failure"`},
		{"bad x", "bad y", `"changed_failure"`},
		{"bad x", "good", `"clean"`},
		{"killed", "bad x", `"unclassified"`},
		{"usage", "bad x", `"unclassified"`},
	} {
		checks, environment, workspace := checkFixture(t, c.before)
		tool := checks.Wrap([]agent.Tool{writeTool{workspace: workspace}})[0]
		if _, err := tool.Execute(context.Background(), jsontext.Value(`{"path":"source.txt","text":"`+c.after+`"}`), environment); err != nil {
			t.Fatal(c, err)
		}
		report := checkStatus(t, checks, environment)
		problem, _ := stringMember(report, "baseline_problem")
		if string(report["classification"]) != c.classification ||
			(problem != "") != (c.classification == `"unclassified"`) {
			t.Error(c, string(mustJSON(report)))
		}
	}
}

func TestChecksReuseJobsAndNeedABaseline(t *testing.T) {
	checks, environment, workspace := checkFixture(t, "bad one")
	run := func() int {
		runCheck(t, checks, environment, `{"action":"run","name":"unit"}`)
		checkStatus(t, checks, environment)
		jobs, _ := checks.jobs.List("session")
		return len(jobs)
	}
	first := run()
	report := checkStatus(t, checks, environment)
	if string(report["classification"]) != `"existing_failure"` {
		t.Error(string(mustJSON(report)))
	}
	if again := run(); again != first {
		t.Error("unchanged inputs started a job", first, again)
	}
	must(t, os.WriteFile(workspace+"/source.txt", []byte("bad two"), 0o600))
	if changed := run(); changed != first+1 {
		t.Error("changed inputs started no job", first, changed)
	}
}

func TestCheckConfigurationBounds(t *testing.T) {
	config := DefaultConfig()
	if len(config.BackgroundChecks) != 0 {
		t.Fatal("checks are not optional")
	}
	config.Tools = []string{"checks"}
	valid := BackgroundCheck{Configuration: "commands.json", Command: "compile", Inputs: []string{"source.txt"}, TimeoutMS: 1000}
	config.BackgroundChecks = map[string]BackgroundCheck{"compile": valid}
	if config.Validate() == nil {
		t.Error("accepted without jobs and bash")
	}
	config.Tools = []string{"checks", "jobs", "bash"}
	if err := config.Validate(); err != nil {
		t.Fatal(err)
	}
	valid.Configuration = "../commands.json"
	config.BackgroundChecks["compile"] = valid
	if config.Validate() == nil {
		t.Error("accepted a path outside the workspace")
	}
}

func TestDetectionTables(t *testing.T) {
	all := func(string) bool { return true }
	for marker, language := range map[string]string{"Cargo.toml": "rust", "package.json": "node", "pyproject.toml": "python",
		"setup.cfg": "python", "requirements.txt": "python", "pytest.ini": "python", "tox.ini": "python", "go.mod": "go",
		"pom.xml": "java", "Gemfile": "ruby", "sample.sln": "dotnet"} {
		if got := detectWorkspace(project(t, map[string]string{marker: ""}), nil, false, all); !slices.Contains(got.Languages, language) {
			t.Error(marker, got.Languages)
		}
	}
	node := func(manifest, lockfile string) detection {
		root := project(t, map[string]string{"package.json": manifest, lockfile: ""})
		return detectWorkspace(root, []trust.Approval{{ProjectRoot: root, Configuration: "package.json",
			SHA256: fmt.Sprintf("%x", sha256.Sum256([]byte(manifest)))}}, false, all)
	}
	for lockfile, manager := range map[string]string{"package-lock.json": "npm", "pnpm-lock.yaml": "pnpm", "yarn.lock": "yarn", "bun.lock": "bun"} {
		got := node(`{"scripts":{"test":"true"}}`, lockfile)
		if !slices.Equal(checkNames(got), []string{"node-test"}) || got.Checkers[0].Command != "'"+manager+"' 'run' 'test'" {
			t.Error(lockfile, got.Checkers)
		}
	}
	got := node(`{"scripts":{"lint":"true"}}`, "package-lock.json")
	if len(got.Checkers) != 0 || !strings.Contains(strings.Join(got.Skipped, "\n"), "no test") {
		t.Error(got.Skipped)
	}
	got = node(`{"scripts":{"test":"$(touch injected)","build":"a'b"}}`, "package-lock.json")
	for _, check := range got.Checkers {
		if strings.Contains(check.Command, "touch") || check.TimeoutMS < 1 || check.TimeoutMS > 110_000 || len(check.Command) > 128 {
			t.Error(check)
		}
	}
	if shellQuote("/bin/a'b") != `'/bin/a'\''b'` {
		t.Error(shellQuote("/bin/a'b"))
	}
}

func TestSixtyFourInputsUseOneBatch(t *testing.T) {
	workspace := t.TempDir()
	environment := &checkEnvironment{workspace: workspace}
	inputs := []string{}
	for i := range 64 {
		name := fmt.Sprintf("input-%d.txt", i)
		must(t, os.WriteFile(workspace+"/"+name, []byte(name), 0o600))
		inputs = append(inputs, name)
	}
	first, err := checkFingerprint(context.Background(), inputs, environment)
	if err != nil || len(first) != 16 || environment.batches.Load() != 1 {
		t.Fatal(first, err)
	}
	must(t, os.WriteFile(workspace+"/"+inputs[12], []byte("changed"), 0o600))
	second, err := checkFingerprint(context.Background(), inputs, environment)
	if err != nil || second == first || environment.batches.Load() != 2 {
		t.Error(second, err)
	}
}

func TestCheckWithoutABaselineIsUnclassified(t *testing.T) {
	checks, environment, _ := checkFixture(t, "bad x")
	identity, err := checks.identity(context.Background(), "unit", environment, nil)
	if err != nil {
		t.Fatal(err)
	}
	id := "check-unit-" + identity.revision + "-" + identity.input
	if _, err := checks.jobs.Start(checks.jobs.Session(), id, identity.shell, identity.timeoutMS, nil); err != nil {
		t.Fatal(err)
	}
	report := checkStatus(t, checks, environment)
	if _, ok := report["baseline_problem"]; ok || string(report["classification"]) != `"unclassified"` {
		t.Error(string(mustJSON(report)))
	}
}
