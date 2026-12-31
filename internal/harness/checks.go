package harness

// Host-configured compiler and test checks. Without a configuration, root
// manifests select a bounded set of checkers.

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	autoCheckLimit = 4
	autoInputLimit = 64
	autoScanLimit  = 1024
	autoScanDepth  = 5
	markerLimit    = 262_144
	inputFileLimit = 1_048_576
	checkPath      = "/usr/local/bin:/usr/bin:/bin"
	baselineWaitMS = 30_000
)

var skippedSourceDirs = []string{".tox", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".next", ".nuxt", "__pycache__",
	"target", "node_modules", "vendor", "dist", "build", "out", "coverage", "venv", "env"}

type detectedCheck struct {
	Command   string `json:"command"`
	Language  string `json:"language"`
	Name      string `json:"name"`
	TimeoutMS uint64 `json:"timeout_ms"`
	inputs    []string
}

type detection struct {
	Checkers   []detectedCheck `json:"checkers"`
	Configured []string        `json:"configured"`
	Languages  []string        `json:"languages"`
	Selection  string          `json:"selection"`
	Skipped    []string        `json:"skipped"`
}

func (d *detection) summary() map[string]any {
	names := []string{}
	for _, check := range d.Checkers {
		names = append(names, check.Name)
	}
	return map[string]any{"languages": d.Languages, "selection": d.Selection, "checkers": names, "configured": d.Configured}
}

func (d *detection) skip(note string) {
	if len(d.Skipped) < 8 {
		note, _ = takeRunes(note, 160)
		d.Skipped = append(d.Skipped, note)
	}
}

func (d *detection) add(name, language, command string, timeoutMS uint64, inputs []string) {
	if len(d.Checkers) < autoCheckLimit && !slices.ContainsFunc(d.Checkers, func(c detectedCheck) bool { return c.Name == name }) {
		d.Checkers = append(d.Checkers, detectedCheck{command, language, name, timeoutMS, inputs})
	}
}

func shellQuote(value string) string { return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'" }

// rootMarker reports a regular file, not a symlink, in the workspace root.
func rootMarker(workspace, name string) bool {
	info, err := os.Lstat(filepath.Join(workspace, name))
	return err == nil && info.Mode().IsRegular()
}

func anyMarker(workspace string, names ...string) bool {
	return slices.ContainsFunc(names, func(name string) bool { return rootMarker(workspace, name) })
}

func rootDirectory(workspace, name string) bool {
	info, err := os.Lstat(filepath.Join(workspace, name))
	return err == nil && info.IsDir()
}

func readRootFile(workspace, name string) string {
	file, err := os.OpenFile(filepath.Join(workspace, name), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return ""
	}
	defer cleanup.Close(file)
	if info, err := file.Stat(); err != nil || !info.Mode().IsRegular() {
		return ""
	}
	data, err := io.ReadAll(io.LimitReader(file, markerLimit+1))
	if err != nil || len(data) > markerLimit {
		return ""
	}
	return string(data)
}

func rootNames(workspace string) []string {
	directory, err := os.Open(workspace)
	if err != nil {
		return nil
	}
	defer cleanup.Close(directory)
	names, _ := directory.Readdirnames(256)
	slices.Sort(names)
	return names
}

func pythonTestable(workspace string) bool {
	if rootDirectory(workspace, "tests") || rootDirectory(workspace, "test") ||
		anyMarker(workspace, "conftest.py", "pytest.ini", "tox.ini") {
		return true
	}
	if slices.ContainsFunc(rootNames(workspace), func(name string) bool {
		return (strings.HasPrefix(name, "test_") || strings.HasSuffix(name, "_test.py")) && strings.HasSuffix(name, ".py")
	}) {
		return true
	}
	return strings.Contains(readRootFile(workspace, "pyproject.toml"), "[tool.pytest") ||
		strings.Contains(readRootFile(workspace, "setup.cfg"), "[tool:pytest]")
}

func dotnetProject(workspace string) bool {
	return slices.ContainsFunc(rootNames(workspace), func(name string) bool {
		name = strings.ToLower(name)
		return slices.ContainsFunc([]string{".sln", ".csproj", ".fsproj", ".vbproj"}, func(extension string) bool {
			return strings.HasSuffix(name, extension)
		})
	})
}

func nodeManager(workspace string) (string, string) {
	var found []string
	for _, manager := range []struct {
		name  string
		locks []string
	}{{"npm", []string{"package-lock.json", "npm-shrinkwrap.json"}}, {"pnpm", []string{"pnpm-lock.yaml"}},
		{"yarn", []string{"yarn.lock"}}, {"bun", []string{"bun.lock", "bun.lockb"}}} {
		if anyMarker(workspace, manager.locks...) {
			found = append(found, manager.name)
		}
	}
	switch len(found) {
	case 1:
		return found[0], ""
	case 0:
		return "", "no recognized package-manager lockfile"
	}
	return "", "multiple package-manager lockfiles are ambiguous"
}

// sandboxExecutable looks a tool up in the PATH of the managed shell, not the
// PATH of the host.
func sandboxExecutable(name string) bool {
	return slices.ContainsFunc(filepath.SplitList(checkPath), func(directory string) bool {
		info, err := os.Stat(filepath.Join(directory, name))
		return err == nil && info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0
	})
}

// sourceExtension is the extension of a name. A leading dot starts a hidden
// name, not an extension.
func sourceExtension(name string) string {
	if dot := strings.LastIndexByte(name, '.'); dot > 0 {
		return name[dot+1:]
	}
	return ""
}

// collectSources leaves out symlinks, hidden or skipped directories, and large
// or special files.
func collectSources(root, relative string, depth int, extensions []string, files map[string]bool, visited *int) {
	if depth > autoScanDepth || *visited >= autoScanLimit {
		return
	}
	entries, _ := os.ReadDir(filepath.Join(root, relative))
	for _, entry := range entries {
		if *visited >= autoScanLimit {
			return
		}
		*visited++
		name, child := entry.Name(), filepath.Join(relative, entry.Name())
		info, err := os.Lstat(filepath.Join(root, child))
		switch {
		case err != nil || info.Mode()&fs.ModeSymlink != 0:
		case info.IsDir():
			if !strings.HasPrefix(name, ".") && !slices.Contains(skippedSourceDirs, name) {
				collectSources(root, child, depth+1, extensions, files, visited)
			}
		case info.Mode().IsRegular() && info.Size() <= inputFileLimit && slices.Contains(extensions, sourceExtension(name)):
			files[child] = true
		}
	}
}

func languageInputs(workspace, language string) []string {
	var markers, extensions []string
	switch language {
	case "rust":
		markers, extensions = []string{"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"}, []string{"rs"}
	case "node":
		markers, extensions = []string{"package.json", "tsconfig.json"},
			[]string{"js", "jsx", "ts", "tsx", "mjs", "cjs", "vue", "svelte"}
	case "python":
		markers, extensions = []string{"pyproject.toml", "setup.cfg", "requirements.txt", "pytest.ini", "tox.ini", "conftest.py"},
			[]string{"py", "pyi"}
	case "go":
		markers, extensions = []string{"go.mod", "go.sum"}, []string{"go"}
	}
	files := map[string]bool{}
	for _, marker := range markers {
		info, err := os.Lstat(filepath.Join(workspace, marker))
		if err == nil && info.Mode().IsRegular() && info.Size() <= inputFileLimit {
			files[marker] = true
		}
	}
	visited := 0
	collectSources(workspace, "", 0, extensions, files, &visited)
	paths := slices.Sorted(maps.Keys(files))
	return paths[:min(len(paths), autoInputLimit)]
}

// detectWorkspace selects checkers from root markers. tools answers for the
// sandbox PATH.
func detectWorkspace(workspace string, approvals []trust.Approval, explicit bool, tools func(string) bool) detection {
	result := detection{Checkers: []detectedCheck{}, Configured: []string{}, Languages: []string{},
		Selection: "none", Skipped: []string{}}
	node := rootMarker(workspace, "package.json")
	for _, language := range []struct {
		name    string
		present bool
	}{
		{"rust", rootMarker(workspace, "Cargo.toml")},
		{"node", node},
		{"typescript", node && rootMarker(workspace, "tsconfig.json")},
		{"python", anyMarker(workspace, "pyproject.toml", "setup.cfg", "requirements.txt", "pytest.ini", "tox.ini")},
		{"go", rootMarker(workspace, "go.mod")},
		{"java", anyMarker(workspace, "pom.xml", "build.gradle")},
		{"kotlin", rootMarker(workspace, "build.gradle.kts")},
		{"ruby", rootMarker(workspace, "Gemfile")},
		{"dotnet", dotnetProject(workspace)},
	} {
		if language.present {
			result.Languages = append(result.Languages, language.name)
		}
	}
	if explicit {
		result.Selection = "explicit"
		result.skip("auto-detection disabled by configured background_checks")
		return result
	}
	has := func(language string) bool { return slices.Contains(result.Languages, language) }
	for _, language := range []string{"java", "kotlin", "ruby", "dotnet"} {
		if has(language) {
			result.skip(language + ": detection only; no low-risk automatic checker")
		}
	}
	if has("rust") {
		result.detectRust(workspace, tools)
	}
	if has("node") {
		result.detectNode(workspace, approvals, tools)
	}
	if has("python") {
		result.detectPython(workspace, tools)
	}
	if has("go") {
		if !tools("go") {
			result.skip("go: go not found in sandbox PATH")
		} else {
			result.add("go-test", "go", "'go' 'test' './...'", 90_000, languageInputs(workspace, "go"))
		}
	}
	if len(result.Checkers) > 0 {
		result.Selection = "detected"
	}
	return result
}

func (d *detection) detectRust(workspace string, tools func(string) bool) {
	if !tools("cargo") {
		d.skip("rust: cargo not found in sandbox PATH")
		return
	}
	inputs := languageInputs(workspace, "rust")
	d.add("rust-test", "rust", "'cargo' 'test'", 90_000, inputs)
	if !tools("cargo-clippy") {
		d.skip("rust-clippy: cargo-clippy not found in sandbox PATH")
		return
	}
	d.add("rust-clippy", "rust", "'cargo' 'clippy'", 60_000, inputs)
}

func (d *detection) detectNode(workspace string, approvals []trust.Approval, tools func(string) bool) {
	_, data, _, err := trust.ApprovedBytes(workspace, "package.json", approvals)
	if err != nil {
		d.skip("node: package.json is untrusted or changed; add its reviewed hash")
		return
	}
	if !jsontext.Value(data).IsValid() {
		d.skip("node: package.json is not valid JSON")
		return
	}
	declared := members(members(data)["scripts"])
	var scripts []string
	for _, name := range []string{"test", "build", "typecheck"} {
		if body, ok := stringMember(declared, name); ok && strings.TrimSpace(body) != "" {
			scripts = append(scripts, name)
		}
	}
	if len(scripts) == 0 {
		d.skip("node: no test, build, or typecheck script")
		return
	}
	manager, reason := nodeManager(workspace)
	switch {
	case reason != "":
		d.skip("node: " + reason)
	case !tools(manager):
		d.skip("node: " + manager + " not found in sandbox PATH")
	default:
		inputs := languageInputs(workspace, "node")
		for _, script := range scripts {
			d.add("node-"+script, "node", shellQuote(manager)+" 'run' "+shellQuote(script), 60_000, inputs)
		}
	}
}

func (d *detection) detectPython(workspace string, tools func(string) bool) {
	switch {
	case !pythonTestable(workspace):
		d.skip("python: no root tests or pytest configuration")
	case !tools("pytest"):
		d.skip("python: pytest not found in sandbox PATH")
	default:
		d.add("python-test", "python", "'pytest'", 60_000, languageInputs(workspace, "python"))
	}
}

// Checks runs checkers as managed jobs. It is the checks tool.
type Checks struct {
	config *Config
	jobs   *Jobs
	tools  func(string) bool
	gate   chan struct{}
}

// NewChecks builds the checks tool.
func NewChecks(config *Config, jobs *Jobs) *Checks {
	return &Checks{config: config, jobs: jobs, tools: sandboxExecutable, gate: make(chan struct{}, 1)}
}

// lock serializes the baseline and the start of a check.
func (c *Checks) lock(ctx context.Context) (func(), error) {
	select {
	case c.gate <- struct{}{}:
		return func() { <-c.gate }, nil
	case <-ctx.Done():
		return nil, sandbox.ErrCancelled
	}
}

func (c *Checks) authorize(ctx context.Context) error {
	toolPolicy := policy.NewToolPolicy(c.config.Mode, c.config.Tools...)
	for _, name := range []string{"checks", "jobs", "bash"} {
		if err := authorizeJobTool(ctx, toolPolicy, name); err != nil {
			return err
		}
	}
	return nil
}

func (c *Checks) detection() detection {
	configured := slices.Sorted(maps.Keys(c.config.BackgroundChecks))
	result := detectWorkspace(c.config.Workspace, c.config.ProjectTrust, len(configured) > 0, c.tools)
	if len(configured) > 0 {
		result.Configured = configured
	}
	return result
}

// checkIdentity is the command of a check and the digests of its definition and
// its input files.
type checkIdentity struct {
	shell, revision, input, scope string
	timeoutMS                     uint64
}

func shortDigest(data []byte) string {
	sum := sha256.Sum256(data)
	return fmt.Sprintf("%x", sum[:8])
}

func checkFingerprint(ctx context.Context, paths []string, environment sandbox.Environment) (string, error) {
	var hashed []byte
	if len(paths) > 0 {
		requests := make([]sandbox.ReadRequest, len(paths))
		for i, path := range paths {
			requests[i] = sandbox.ReadRequest{Path: path}
		}
		if ctx.Err() != nil {
			return "", sandbox.ErrCancelled
		}
		output, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpReadBatch, Requests: requests})
		if err != nil {
			return "", err
		}
		if output.ExitCode != 0 {
			return "", webFailed("batch fingerprint exited with code " + strconv.Itoa(int(output.ExitCode)))
		}
		var entries []sandbox.ReadBatchEntry
		if err := json.Unmarshal([]byte(output.Stdout), &entries); err != nil {
			return "", webFailed("invalid batch fingerprint result: " + err.Error())
		}
		if len(entries) != len(paths) {
			return "", webFailed("batch fingerprint returned the wrong entry count")
		}
		for i, entry := range entries {
			switch {
			case entry.Error != "" && entry.Denied:
				return "", questionDenied(entry.Error)
			case entry.Error != "":
				return "", webFailed(entry.Error)
			case entry.Hash == "":
				return "", webFailed("batch fingerprint returned no hash")
			}
			hashed = binary.LittleEndian.AppendUint64(hashed, uint64(len(paths[i])))
			hashed = append(append(hashed, paths[i]...), entry.Hash...)
		}
	}
	return shortDigest(hashed), nil
}

// identity resolves a configured check, or else a detected one.
func (c *Checks) identity(ctx context.Context, name string, environment sandbox.Environment, detected *detection) (checkIdentity, error) {
	var none, identity checkIdentity
	if err := c.authorize(ctx); err != nil {
		return none, err
	}
	var inputs []string
	if check, ok := c.config.BackgroundChecks[name]; ok {
		command, err := c.config.ProjectCommand(check.Configuration, "checks", check.Command)
		if err != nil {
			if _, known := errors.AsType[*sandbox.Error](err); known {
				return none, err
			}
			return none, questionDenied(err.Error())
		}
		words := []string{shellQuote(command.Program())}
		for _, argument := range command.Arguments() {
			words = append(words, shellQuote(argument))
		}
		identity = checkIdentity{
			shell:     strings.Join(words, " "),
			revision:  shortDigest(binary.LittleEndian.AppendUint64([]byte(command.ConfigurationSHA256()), check.TimeoutMS)),
			scope:     "explicit_files",
			timeoutMS: check.TimeoutMS,
		}
		inputs = check.Inputs
	} else {
		if len(c.config.BackgroundChecks) > 0 {
			return none, questionDenied("unknown configured check")
		}
		if detected == nil {
			fresh := c.detection()
			detected = &fresh
		}
		index := slices.IndexFunc(detected.Checkers, func(check detectedCheck) bool { return check.Name == name })
		if index < 0 {
			if len(detected.Checkers) == 0 {
				return none, questionDenied("no detected checks are available")
			}
			var available []string
			for _, check := range detected.Checkers {
				available = append(available, check.Name)
			}
			return none, questionDenied("unknown detected check; available: " + strings.Join(available, ", "))
		}
		check := detected.Checkers[index]
		identity = checkIdentity{
			shell:     check.Command,
			revision:  shortDigest(binary.LittleEndian.AppendUint64([]byte("spore-auto-check-v1\x00"+check.Command), check.TimeoutMS)),
			scope:     "bounded_language_files",
			timeoutMS: check.TimeoutMS,
		}
		inputs = check.inputs
	}
	var err error
	identity.input, err = checkFingerprint(ctx, inputs, environment)
	return identity, err
}

func jobIndex(jobs []protocol.JobSummary, match func(protocol.JobSummary) bool) *protocol.JobSummary {
	if i := slices.IndexFunc(jobs, match); i >= 0 {
		return &jobs[i]
	}
	return nil
}

// baseline records one result of a check revision before an edit.
func (c *Checks) baseline(ctx context.Context, name string, environment sandbox.Environment) error {
	identity, err := c.identity(ctx, name, environment, nil)
	if err != nil {
		return err
	}
	session := c.jobs.Session()
	jobs, err := c.jobs.List(session)
	if err != nil {
		return jobError(err)
	}
	prefix := "base-" + name + "-" + identity.revision + "-"
	id := prefix + identity.input
	if existing := jobIndex(jobs, func(job protocol.JobSummary) bool { return strings.HasPrefix(job.ID, prefix) }); existing != nil {
		id = existing.ID
	} else if _, err := c.jobs.Start(session, id, identity.shell, identity.timeoutMS, nil); err != nil {
		return jobError(err)
	}
	result, err := c.jobs.Wait(ctx, session, id, baselineWaitMS)
	if err == nil && result.Status == protocol.JobRunning {
		_, err = c.jobs.Cancel(session, id)
	}
	return jobError(err)
}

// schedule starts the check for the current inputs and cancels an older one.
func (c *Checks) schedule(ctx context.Context, name string, environment sandbox.Environment) (protocol.JobSummary, error) {
	var none protocol.JobSummary
	identity, err := c.identity(ctx, name, environment, nil)
	if err != nil {
		return none, err
	}
	session := c.jobs.Session()
	jobs, err := c.jobs.List(session)
	if err != nil {
		return none, jobError(err)
	}
	prefix := "check-" + name + "-" + identity.revision + "-"
	id := prefix + identity.input
	for _, job := range jobs {
		if job.ID == "base-"+name+"-"+identity.revision+"-"+identity.input {
			return job, nil
		}
		if job.Status == protocol.JobRunning && strings.HasPrefix(job.ID, prefix) && job.ID != id {
			if _, err := c.jobs.Cancel(session, job.ID); err != nil {
				return none, jobError(err)
			}
		}
	}
	job, err := c.jobs.Start(session, id, identity.shell, identity.timeoutMS, nil)
	return job, jobError(err)
}

// validFailure reports an exit code that says something about the code: not a
// timeout (124), a usage error (125) or a cancellation (130).
func validFailure(job *protocol.JobSummary) bool {
	return job.ExitCode != nil && *job.ExitCode > 0 && !slices.Contains([]int32{124, 125, 130}, *job.ExitCode)
}

func baselineProblem(baseline *protocol.JobSummary) string {
	if baseline.Status == protocol.JobFailed {
		if baseline.ExitCode != nil && !validFailure(baseline) {
			return fmt.Sprintf("baseline ended with exit code %d, so it is not a valid comparison", *baseline.ExitCode)
		}
		return "baseline output was truncated"
	}
	// The wire name timed_out reads as TimedOut.
	var status string
	for word := range strings.SplitSeq(strings.Trim(string(mustJSON(baseline.Status)), `"`), "_") {
		if word != "" {
			status += strings.ToUpper(word[:1]) + word[1:]
		}
	}
	return "baseline ended with status " + status
}

func sameOutput(a, b JobResult) bool {
	return jsonEqual(mustJSON(a.Output), mustJSON(b.Output)) && jsonEqual(mustJSON(a.Error), mustJSON(b.Error))
}

// report compares the result of the current inputs with the baseline.
func (c *Checks) report(ctx context.Context, name string, environment sandbox.Environment) (map[string]any, error) {
	detected := c.detection()
	identity, err := c.identity(ctx, name, environment, &detected)
	if err != nil {
		return nil, err
	}
	session := c.jobs.Session()
	jobs, err := c.jobs.List(session)
	if err != nil {
		return nil, jobError(err)
	}
	suffix := name + "-" + identity.revision + "-" + identity.input
	current := jobIndex(jobs, func(job protocol.JobSummary) bool { return job.ID == "check-"+suffix || job.ID == "base-"+suffix })
	baseline := jobIndex(jobs, func(job protocol.JobSummary) bool {
		return strings.HasPrefix(job.ID, "base-"+name+"-"+identity.revision+"-")
	})
	if current == nil {
		return map[string]any{"check": name, "stale": true, "message": "no result matches current inputs",
			"detection": detected.summary()}, nil
	}
	output, err := c.jobs.Output(session, current.ID)
	if err != nil {
		return nil, jobError(err)
	}
	report := map[string]any{"check": name, "stale": false, "classification": "unclassified", "input_scope": identity.scope,
		"workspace_snapshot": false, "detection": detected.summary(), "job": output}
	switch {
	case current.Status == protocol.JobSucceeded:
		report["classification"] = "clean"
	case current.Status != protocol.JobFailed || current.Truncated || !validFailure(current) || baseline == nil:
	case baseline.Status == protocol.JobSucceeded:
		report["classification"] = "new_failure"
	case baseline.Status == protocol.JobFailed && !baseline.Truncated && validFailure(baseline):
		before, err := c.jobs.Output(session, baseline.ID)
		if err != nil {
			return nil, jobError(err)
		}
		report["classification"] = "changed_failure"
		if sameOutput(before, output) {
			report["classification"] = "existing_failure"
		}
	default:
		report["baseline_problem"] = baselineProblem(baseline)
	}
	return report, nil
}

// Definition of the checks tool.
func (*Checks) Definition() models.ToolDefinition {
	return models.ToolDefinition{
		Name:        "checks",
		Description: "Run, inspect, or detect a host-configured compiler/test check. Explicit background_checks stay authoritative. When none are configured, root manifests select a bounded set of checkers (Rust, Node, Python, Go) shown by `detect` or `status` without a name. Detected checkers are never scheduled by edits; run one explicitly. Node scripts require a reviewed package.json hash. Requires EXEC, jobs, bash, and sandbox policy.",
		Parameters:  jsontext.Value(`{"additionalProperties":false,"properties":{"action":{"enum":["run","status","detect"],"type":"string"},"name":{"type":"string"}},"required":["action"],"type":"object"}`),
	}
}

// ReadOnly is false: a check runs project code.
func (*Checks) ReadOnly() bool { return false }

// Execute runs, reports or detects checks.
func (c *Checks) Execute(ctx context.Context, data jsontext.Value, environment sandbox.Environment) (string, error) {
	var arguments struct {
		protocol.Closed
		Action string  `json:"action"`
		Name   *string `json:"name"`
	}
	if err := protocol.Decode(data, &arguments); err != nil {
		return "", questionDenied(err.Error())
	}
	var value any
	var err error
	switch {
	case arguments.Action == "run" && arguments.Name == nil:
		return "", questionDenied("check run requires name")
	case arguments.Action == "run":
		var unlock func()
		if unlock, err = c.lock(ctx); err != nil {
			return "", err
		}
		defer unlock()
		if err = c.baseline(ctx, *arguments.Name, environment); err == nil {
			value, err = c.schedule(ctx, *arguments.Name, environment)
		}
	case arguments.Action == "status" && arguments.Name != nil:
		value, err = c.report(ctx, *arguments.Name, environment)
	case arguments.Action == "detect" && arguments.Name != nil:
		return "", questionDenied("check detect does not take a name")
	case arguments.Action == "status" || arguments.Action == "detect":
		if err = c.authorize(ctx); err == nil {
			value = c.detection()
		}
	default:
		return "", questionDenied("unknown check action")
	}
	if err != nil {
		return "", err
	}
	return string(mustJSON(value)), nil
}

// Wrap makes the write and edit tools run the checks of the changed files.
func (c *Checks) Wrap(tools []agent.Tool) []agent.Tool {
	for i, tool := range tools {
		if name := tool.Definition().Name; name == "write" || name == "edit" {
			tools[i] = &afterEdit{tool, c}
		}
	}
	return tools
}

type afterEdit struct {
	agent.Tool
	checks *Checks
}

// ResetSession forwards to the wrapped tool.
func (a *afterEdit) ResetSession() {
	if inner, ok := a.Tool.(agent.SessionResetter); ok {
		inner.ResetSession()
	}
}

// PromptSnippet forwards to the wrapped tool.
func (a *afterEdit) PromptSnippet() string {
	if inner, ok := a.Tool.(agent.Snippeter); ok {
		return inner.PromptSnippet()
	}
	return ""
}

// checkedPath removes the workspace prefix and the "." components.
func checkedPath(workspace, path string) string {
	if rest, ok := strings.CutPrefix(path, strings.TrimRight(workspace, "/")+"/"); ok {
		path = rest
	}
	parts := slices.DeleteFunc(strings.Split(path, "/"), func(part string) bool { return part == "" || part == "." })
	if strings.HasPrefix(path, "/") {
		return "/" + strings.Join(parts, "/")
	}
	return strings.Join(parts, "/")
}

// affected names the configured checks that read a file of this mutation.
func (c *Checks) affected(arguments map[string]jsontext.Value) []string {
	var paths []string
	add := func(object map[string]jsontext.Value) {
		if path, ok := stringMember(object, "path"); ok {
			path = checkedPath(c.config.Workspace, path)
			// A sandbox path names the same file.
			paths = append(paths, checkedPath(effectiveWorkspace(c.config), path))
		}
	}
	add(arguments)
	var files []jsontext.Value
	if raw := arguments["files"]; raw.Kind() == '[' && json.Unmarshal(raw, &files) == nil {
		for _, file := range files {
			add(members(file))
		}
	}
	var names []string
	for _, name := range slices.Sorted(maps.Keys(c.config.BackgroundChecks)) {
		if slices.ContainsFunc(c.config.BackgroundChecks[name].Inputs, func(input string) bool {
			return slices.Contains(paths, checkedPath("\x00", input))
		}) {
			names = append(names, name)
		}
	}
	return names
}

// Execute records a baseline, mutates once and starts the affected checks.
func (a *afterEdit) Execute(ctx context.Context, data jsontext.Value, environment sandbox.Environment) (string, error) {
	arguments := members(data)
	_, hasFiles := arguments["files"]
	batch := hasFiles && a.Definition().Name == "edit"
	names := a.checks.affected(arguments)
	if len(names) == 0 {
		return a.Tool.Execute(ctx, data, environment)
	}
	unlock, err := a.checks.lock(ctx)
	if err != nil {
		return "", err
	}
	defer unlock()
	notes := []map[string]any{}
	for _, name := range names {
		if err := a.checks.baseline(ctx, name, environment); err != nil {
			notes = append(notes, map[string]any{"check": name, "baseline_unavailable": err.Error()})
		}
	}
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	written, writeErr := a.Tool.Execute(ctx, data, environment)
	// A batch error can follow successful writes, so its checks still start.
	if writeErr != nil && !batch {
		return written, writeErr
	}
	for _, name := range names {
		if job, err := a.checks.schedule(ctx, name, environment); err != nil {
			notes = append(notes, map[string]any{"check": name, "check_unavailable": err.Error()})
		} else {
			notes = append(notes, map[string]any{"check": name, "scheduled": job})
		}
	}
	if writeErr != nil {
		return written, writeErr
	}
	return written + "\n[background-checks]\n" + string(mustJSON(map[string]any{"write_succeeded": true, "checks": notes})), nil
}
