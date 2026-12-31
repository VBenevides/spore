package tools

import (
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
)

func TestShellWritesDetect(t *testing.T) {
	detect := DetectShellWrites
	report := detect("echo hi > out.txt")
	if !report.Detected || len(report.Kinds) != 1 || report.Kinds[0] != WriteRedirect || len(report.Paths) != 1 || report.Paths[0] != "out.txt" {
		t.Fatalf("redirect %+v", report)
	}
	report = detect("printf hi >> log.txt")
	if len(report.Kinds) != 1 || report.Kinds[0] != WriteAppend || report.Paths[0] != "log.txt" {
		t.Fatalf("append %+v", report)
	}
	report = detect("cat input 2> err.log")
	if len(report.Kinds) != 1 || report.Kinds[0] != WriteRedirect || report.Paths[0] != "err.log" {
		t.Fatalf("stderr redirect %+v", report)
	}
	report = detect("cat < input > output")
	if len(report.Paths) != 1 || report.Paths[0] != "output" {
		t.Fatalf("input redirect %+v", report)
	}
	for _, command := range []string{"echo hi > /dev/null", "echo hi 2>&1", "echo hi >&-", "tee", "sed -n 's/a/b/p' file.txt", "sed 's/a/b/' file.txt", "rm", "find . -type f -print", "echo --version"} {
		if detect(command).Detected {
			t.Errorf("%q detected", command)
		}
	}
	if report = detect("echo hi &>> build.log"); len(report.Paths) == 0 || len(report.Kinds) != 1 || report.Kinds[0] != WriteAppend {
		t.Fatalf("append redir %+v", report)
	}
	if report = detect("cat input | tee output"); len(report.Kinds) != 1 || report.Kinds[0] != WriteTee || report.Paths[0] != "output" {
		t.Fatalf("tee %+v", report)
	}
	if report = detect("tee -a log.txt"); len(report.Kinds) != 2 || report.Kinds[0] != WriteAppend || report.Kinds[1] != WriteTee || report.Paths[0] != "log.txt" {
		t.Fatalf("tee -a %+v", report)
	}
	for _, test := range []struct {
		command string
		kind    WriteKind
		paths   []string
	}{
		{"sed -i 's/a/b/' file.txt", WriteInPlaceEdit, []string{"file.txt"}},
		{"sed -i.bak 's/a/b/' file.txt", WriteInPlaceEdit, []string{"file.txt"}},
		{"sed -i -e 's/a/b/' file.txt", WriteInPlaceEdit, []string{"file.txt"}},
		{"perl -pi -e 's/a/b/' file.txt", WriteInPlaceEdit, []string{"file.txt"}},
		{"cp -r src dst", WriteCopy, []string{"src", "dst"}},
		{"mv a b", WriteMove, []string{"a", "b"}},
		{"rm -rf target", WriteRemove, []string{"target"}},
		{"mkdir -p dir", WriteDirectory, []string{"dir"}},
		{"touch -d 2020-01-01 file.txt", WriteTouch, []string{"file.txt"}},
	} {
		got := detect(test.command)
		if len(got.Kinds) != 1 || got.Kinds[0] != test.kind || strings.Join(got.Paths, ",") != strings.Join(test.paths, ",") {
			t.Errorf("%s: %+v", test.command, got)
		}
	}
	for _, command := range []string{
		"npm install", "npm ci", "pnpm add left-pad", "yarn install", "bun install",
		"cargo install ripgrep", "pip install requests", "python -m pip install requests",
		"apt-get install -y curl", "dnf install curl", "pacman -S curl",
		"go install example.com/tool@latest", "gem install rake", "brew install jq",
		"composer require vendor/package",
	} {
		found := false
		for _, kind := range detect(command).Kinds {
			if kind == WritePackageInstall {
				found = true
			}
		}
		if !found {
			t.Errorf("%q not detected as package install: %+v", command, detect(command))
		}
	}
	for _, command := range []string{
		"npm test", "npm run build", "cargo build", "apt-get update", "pip list",
		"npm install --dry-run", "go test ./...",
	} {
		if detect(command).Detected {
			t.Errorf("%q detected", command)
		}
	}
	for _, command := range []string{
		"echo \"rm -rf /\"", "echo 'cp a b'", "grep 'tee' file", "printf '> out'",
		"git log --grep=rm", "echo hi # rm -rf /", "echo $(rm -rf /)",
		"echo `rm -rf /`", "echo \"$(rm -rf /)\"", "[[ $left > $right ]]",
		"case x in rm) echo no ;; esac", "find . -name '*.rs'",
	} {
		if detect(command).Detected {
			t.Errorf("%q detected: %+v", command, detect(command))
		}
	}
	if report = detect("echo $(rm -rf /)"); !report.Opaque {
		t.Error("substitution not opaque")
	}
	if report = detect("echo hi > \"$OUT\""); !report.Detected || len(report.Kinds) != 1 || report.Kinds[0] != WriteRedirect || len(report.Paths) != 0 || !report.Opaque {
		t.Errorf("dynamic redirect %+v", report)
	}
	if report = detect("echo hi > 'file with space.txt'"); len(report.Paths) != 1 || report.Paths[0] != "file with space.txt" {
		t.Errorf("space redirect %+v", report)
	}
	if report = detect("rm \"file with space.txt\""); len(report.Kinds) != 1 || report.Kinds[0] != WriteRemove || len(report.Paths) != 1 || report.Paths[0] != "file with space.txt" {
		t.Errorf("space rm %+v", report)
	}
	if report = detect("rm -rf \"$DIR\""); len(report.Kinds) != 1 || report.Kinds[0] != WriteRemove || len(report.Paths) != 0 || !report.Opaque {
		t.Errorf("dynamic rm %+v", report)
	}
	report = detect("cat > out.txt <<EOF\nrm -rf /\nEOF\n")
	if len(report.Kinds) != 1 || report.Kinds[0] != WriteRedirect || report.Paths[0] != "out.txt" || containsKind(report.Kinds, WriteRemove) {
		t.Errorf("heredoc redirect %+v", report)
	}
	if detect("cat <<EOF\nrm -rf /\nEOF\n").Detected || detect("cat <<'EOF'\ncp a b\nEOF\n").Detected {
		t.Error("heredoc body detected")
	}
	if report = detect("cat <<EOF > out.txt\nsafe data\nEOF\n"); len(report.Paths) != 1 || report.Paths[0] != "out.txt" {
		t.Errorf("heredoc after redirect %+v", report)
	}
	for _, command := range []string{"sudo tee /etc/file", "env FOO=1 rm -rf target", "command rm file", "timeout 5 rm file", "nice -n 5 rm file", "/bin/rm file"} {
		if !detect(command).Detected {
			t.Errorf("%q not detected", command)
		}
	}
	if report = detect("find . -type f -exec rm {} +"); !containsKind(report.Kinds, WriteRemove) {
		t.Errorf("find exec %+v", report)
	}
	var names []string
	for index := 0; index < 100; index++ {
		names = append(names, "file-"+intText(index))
	}
	command := "rm " + strings.Join(names, " ")
	first, second := detect(command), detect(command)
	if first.ToJSON() != second.ToJSON() || len(first.Paths) != 64 || !first.Truncated {
		t.Errorf("bounded %+v", first)
	}
	long := "rm " + strings.Repeat("x", maxScanBytes+10)
	if !detect(long).Truncated || !detect(long).Detected {
		t.Error("long command not truncated/detected")
	}
	var parsed map[string]any
	if err := json.Unmarshal([]byte(detect("echo hi > out.txt").ToJSON()), &parsed); err != nil {
		t.Fatal(err)
	}
	if parsed["detected"] != true || parsed["kinds"].([]any)[0] != "redirect" || parsed["paths"].([]any)[0] != "out.txt" {
		t.Errorf("json %v", parsed)
	}
}

func containsKind(kinds []WriteKind, kind WriteKind) bool {
	for _, item := range kinds {
		if item == kind {
			return true
		}
	}
	return false
}

func TestReductionClassify(t *testing.T) {
	for _, test := range []struct {
		command string
		family  family
		mode    mode
	}{
		{"cargo test", familyCargo, modeTest},
		{"cd /app && cargo test", familyCargo, modeTest},
		{"cd ../repo && npm test", familyNpm, modeTest},
		{"cd /app && npx mocha test/*.js --reporter dot", familyMocha, modeTest},
		{"./node_modules/.bin/mocha", familyMocha, modeTest},
		{"npx mocha test/hash.js --timeout 60000", familyMocha, modeTest},
		{"cd /app && npx --no-install mocha test/hash.js --timeout 60000", familyMocha, modeTest},
		{"cargo test --workspace --all-features --locked --offline", familyCargo, modeTest},
		{"cargo test -p spore-tools --test output filter --locked", familyCargo, modeTest},
		{"cargo +nightly test --workspace", familyCargo, modeTest},
		{"cargo build", familyCargo, modeBuild},
		{"cargo check -p spore-tools", familyCargo, modeBuild},
		{"cargo clippy --workspace --all-targets -- -D warnings", familyCargo, modeBuild},
		{"npm test", familyNpm, modeTest},
		{"npm run build", familyNpm, modeBuild},
		{"npm ci", familyNpm, modeInstall},
		{"pnpm test", familyPnpm, modeTest},
		{"pnpm run build", familyPnpm, modeBuild},
		{"pnpm install", familyPnpm, modeInstall},
		{"yarn test", familyYarn, modeTest},
		{"yarn build", familyYarn, modeBuild},
		{"yarn", familyYarn, modeInstall},
		{"bun test", familyBun, modeTest},
		{"bun run build", familyBun, modeBuild},
		{"bun install", familyBun, modeInstall},
		{"pytest -q", familyPytest, modeTest},
		{"python -m pytest", familyPytest, modeTest},
		{"python3.12 -m pytest tests/", familyPytest, modeTest},
		{"go test ./...", familyGoTest, modeTest},
		{"make -j4", familyMake, modeBuild},
		{"git status --short", familyGitStatus, modeStatus},
		{"git diff --stat", familyGitDiff, modeDiff},
		{"git log --oneline -5", familyGitLog, modeLog},
		{"rg -n needle src/", familyRg, modeSearch},
		{"grep -rn needle src/", familyGrep, modeSearch},
		{"ls -la", familyLs, modeList},
		{"find . -name needle", familyFind, modeList},
		{"docker ps", familyDocker, modeList},
		{"docker logs container", familyDocker, modeLog},
		{"podman images", familyPodman, modeList},
	} {
		got, ok := classify(test.command)
		if !ok || got.family != test.family || got.mode != test.mode {
			t.Errorf("%s: %+v %v", test.command, got, ok)
		}
	}
	for _, command := range []string{
		"cd /app && cd src && cargo test", "cd /app && cargo test && echo ok",
		"cd /app && cargo test | cat", "cd /app && cargo test 2>&1",
		"cd /app && cargo test; true", "cd /app && unknown command",
		"cd /app && npx other-runner", "cd -- /app && cargo test", "cd - && cargo test",
		"cd /app; false && cargo test", "cd /app || true && cargo test",
		"cd $(pwd) && cargo test", "cd \"/app\" && cargo test", "cd  /app && cargo test",
		"cd /app &&  cargo test", "cd /app && ",
		"cd /app && npx mocha test/*.js > output.log", "cargo test | cat",
		"cargo test; true", "cargo test && echo ok", "cargo test || true",
		"cargo test > output.log", "cargo test < input", "cargo test $(true)",
		"cargo test `true`", "cargo test --workspace\ncargo build", "cargo test\n",
		" cargo test", "cargo  test", "cargo test ", "cargo test --features \"foo bar\"",
		"cargo test *", "cargo test # comment", "cargo test \\",
		"cargo test -- --test-threads=1; rm -rf target", "env RUST_BACKTRACE=1 cargo test",
		"cargo run -- test", "cargo build-script test", "cargo test\t--workspace",
		"cargo +nightly", "npm test | cat", "npm test && npm run build",
		"git status; rm -rf target", "pytest --ignore=\"a b\"", "pytest tests/*",
		"go build ./...", "git show HEAD", "docker run image", "python -c pass",
		"echo hello", "rm -rf target",
	} {
		if got, ok := classify(command); ok {
			t.Errorf("%q classified %+v", command, got)
		}
	}
}

func reduceForTest(profile profile, output *sandbox.Output, host, visible string) (Capture, error) {
	var captureDirectory func() (string, string)
	if host != "" {
		captureDirectory = func() (string, string) { return host, visible }
	}
	return captureAndReduce(&profile, output, captureDirectory)
}

func capturePathFromOutput(text string) string {
	_, rest, found := strings.Cut(text, "Private raw capture: ")
	if !found {
		return ""
	}
	reference, _, _ := strings.Cut(rest, ". Retained")
	return reference
}

func TestReductionFamiliesAndBounds(t *testing.T) {
	host := t.TempDir()
	var cargoLog strings.Builder
	for index := 0; index < 100; index++ {
		cargoLog.WriteString("test suite::case_" + intText(index) + " ... ok\n")
	}
	cargoLog.WriteString("test result: ok. 100 passed\n")
	output := sandbox.Output{Stdout: cargoLog.String(), Stderr: "warning: keep stderr"}
	p, _ := classify("cargo test")
	capture, err := reduceForTest(p, &output, host, "/output")
	if err != nil || !capture.Reduced {
		t.Fatal(err, capture)
	}
	if strings.Contains(output.Stdout, "case_99") || !strings.Contains(output.Stdout, "100 successful test lines") ||
		!strings.Contains(output.Stdout, "test result: ok") || output.Stderr != "warning: keep stderr" {
		t.Fatalf("cargo reduction %q", output.Stdout)
	}
	reference := capturePathFromOutput(output.Stdout)
	if !strings.HasPrefix(reference, "/output/") || strings.Contains(output.Stdout, host) {
		t.Fatalf("reference %q", reference)
	}
	hostPath := filepath.Join(host, strings.TrimPrefix(reference, "/output"))
	var raw map[string]any
	data, err := os.ReadFile(hostPath)
	if err != nil {
		t.Fatal(err)
	}
	if json.Unmarshal(data, &raw) != nil || raw["stdout"] != cargoLog.String() {
		t.Fatal("raw capture mismatch")
	}
	info, _ := os.Stat(hostPath)
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("mode %v", info.Mode().Perm())
	}

	// A missing storage directory must not be created or replaced.
	missing := filepath.Join(host, "missing")
	original := cargoLog.String()
	output = sandbox.Output{Stdout: original, Stderr: "warning: keep stderr"}
	if _, err := reduceForTest(p, &output, missing, "/output"); err == nil {
		t.Fatal("missing storage accepted")
	}
	if output.Stdout != original || output.Stderr != "warning: keep stderr" {
		t.Fatal("failed capture changed output")
	}
	if _, err := os.Stat(missing); err == nil {
		t.Fatal("missing storage was created")
	}
}

func TestReductionControlSequencesAndSmallChanges(t *testing.T) {
	host := t.TempDir()
	original := "\x1b[31mred\x1b[0m\n" +
		"\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\\n" +
		"progress 1\rprogress 2\rDone\n" +
		"\x1b[?25l\x07\x08\x00\tindented\n"
	output := sandbox.Output{Stdout: original, Stderr: "warning: keep stderr"}
	p, _ := classify("pytest -q")
	capture, err := reduceForTest(p, &output, host, host)
	if err != nil {
		t.Fatal(err)
	}
	if !capture.Reduced || strings.Contains(output.Stdout, "\x1b") || strings.Contains(output.Stdout, "\r") {
		t.Fatalf("controls remain %q", output.Stdout)
	}
	for _, r := range output.Stdout {
		if r != '\n' && r != '\t' && (r < 0x20 || r == 0x7f) {
			t.Fatalf("control remains %U", r)
		}
	}
	for _, want := range []string{"red", "link", "Done", " indented", "terminal control sequences"} {
		if !strings.Contains(output.Stdout, want) {
			t.Fatalf("missing %q in %q", want, output.Stdout)
		}
	}
	data, _ := os.ReadFile(capturePathFromOutput(output.Stdout))
	var raw map[string]any
	if err := json.Unmarshal(data, &raw); err != nil {
		t.Fatal(err)
	}
	if raw["stdout"] != original {
		t.Fatalf("raw capture mismatch: got %q want %q (raw %s)", raw["stdout"], original, data)
	}

	small := sandbox.Output{Stdout: "test suite::case ... ok\n", Stderr: "warning: keep stderr"}
	if _, err := reduceForTest(p, &small, host, "/output"); err != nil || small.Stdout != "test suite::case ... ok\n" {
		t.Fatalf("small changed %q %v", small.Stdout, err)
	}
}

func TestReductionNoiseHelpers(t *testing.T) {
	for _, line := range []string{"Done in 1.2s using pnpm v9.0.0\n", "Done in 1.2s.\n"} {
		if nodeInstallNotice(line) {
			t.Errorf("%q removed", line)
		}
	}
	if !nodeInstallNotice("Progress: resolved 99, reused 0, downloaded 0, added 0\n") {
		t.Error("pnpm progress kept")
	}
	for _, line := range []string{"> demo@1.0.0 test\n", "> @scope/demo@1.0.0 test /workspace\n", "> jest\n"} {
		if !nodeScriptBanner(line) {
			t.Errorf("%q not banner", line)
		}
	}
	for _, line := range []string{"> two words\n", "> two words with more\n", "> jest --watch\n", "> @scope/demo test\n", "> demo@ test\n", "> \n", ">done\n"} {
		if nodeScriptBanner(line) {
			t.Errorf("%q banner", line)
		}
	}
	for _, line := range []string{"[ 0%] Building C object CMakeFiles/x.dir/x.c.o\n", "[  9%] Linking C executable app\n", "[ 10%] Building C object CMakeFiles/y.dir/y.c.o\n", "[100%] Linking C executable app\n"} {
		if !cmakeProgress(line) {
			t.Errorf("%q not progress", line)
		}
	}
	for _, line := range []string{"[%] Building C object x.c.o\n", "[  %] Linking C executable app\n", "[ 10%] Built target app\n", "[ 10%] Scanning dependencies\n"} {
		if cmakeProgress(line) {
			t.Errorf("%q progress", line)
		}
	}
}

func TestReductionErrorsAndBoundsUnchanged(t *testing.T) {
	host := t.TempDir()
	var original strings.Builder
	for index := 0; index < 100; index++ {
		original.WriteString("test suite::case_" + intText(index) + " ... ok\n")
	}
	p, _ := classify("cargo test")
	for _, test := range []struct {
		exit      int
		truncated bool
		stdout    string
	}{
		{1, false, original.String()},
		{0, true, original.String()},
		{0, false, strings.Repeat("x", maxReductionInputBytes+1)},
	} {
		output := sandbox.Output{Stdout: test.stdout, Stderr: "error", ExitCode: test.exit, Truncated: test.truncated}
		if _, err := reduceForTest(p, &output, host, "/output"); err != nil {
			t.Fatal(err)
		}
		if output.Stdout != test.stdout || output.Stderr != "error" || output.ExitCode != test.exit {
			t.Error("ineligible output changed")
		}
	}
}

func TestOutputCaptureRoundTrip(t *testing.T) {
	// Keep context imported for parity with tools tests and ensure output fields marshal.
	_ = context.Background()
	root := t.TempDir()
	environment := testEnvironment(t, root)
	output, err := environment.Execute(context.Background(), sandbox.Operation{
		Kind: sandbox.OpShell, Command: "printf hello", TimeoutMS: 5000,
	})
	if err != nil || output.Stdout != "hello" {
		t.Fatal(output, err)
	}
}

func TestParseReadReceiptAndShellReads(t *testing.T) {
	const version = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	parse := func(v, r string) (receipt, bool) {
		return parseReadReceipt("Version: " + v + "\nRead-Range: " + r + "\n")
	}
	if receipt, ok := parse(version, "2-9"); !ok || receipt.Start != 2 || receipt.End != 9 || receipt.Version != version {
		t.Fatal(receipt, ok)
	}
	if receipt, ok := parse(version, "1-0"); !ok || receipt.Start != 1 || receipt.End != 0 {
		t.Fatal(receipt, ok)
	}
	if _, ok := parse(strings.Repeat("0", 63)+"g", "1-1"); ok {
		t.Fatal("non-hex accepted")
	}
	for _, value := range []string{"0-1", "5-4", "2-1", "1-2-3", "1-", "-1", "1--2", "1 -2"} {
		if _, ok := parse(version, value); ok {
			t.Fatalf("range %q accepted", value)
		}
	}
	for _, text := range []string{
		"",
		"Version: " + version + "\n",
		"Read-Range: 1-1\n",
		"Version: " + version + "\nRange: 1-1\n",
		"Version:" + version + "\nRead-Range: 1-1\n",
		"Version: " + version + "\nRead-Range:1-1\n",
	} {
		if _, ok := parseReadReceipt(text); ok {
			t.Fatalf("header text %q accepted", text)
		}
	}
	for _, command := range []string{
		"sed --in-place -n '1,2p' file",
		"sed --in-place=.bak -n '1,2p' file",
		"sed -ni '1,2p' file",
		"sed -Ei 's/a/b/' file",
	} {
		if _, ok := simpleShellReads(command); ok {
			t.Fatalf("%q recognized as read", command)
		}
	}
	if _, ok := simpleShellReads("sed -n '1,2p' file"); !ok {
		t.Fatal("sed read not recognized")
	}
	// Rust integer parsing accepts a leading plus.
	if receipt, ok := parse(version, "+1-+2"); !ok || receipt.Start != 1 || receipt.End != 2 {
		t.Fatal("leading plus", receipt, ok)
	}
}

func TestReceiptBookMergeAndVersions(t *testing.T) {
	const version = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	book := newReceiptBook()
	event := book.beginRead("file")
	for _, pair := range [][2]uint64{{1, 3}, {4, 6}, {10, 12}, {11, 15}} {
		book.recordRead("file", receipt{version, pair[0], pair[1]}, event)
	}
	ranges := book.Receipts["file"]
	if len(ranges) != 2 || ranges[0] != (receipt{version, 1, 6}) || ranges[1] != (receipt{version, 10, 15}) {
		t.Fatalf("merged %+v", ranges)
	}
	second := book.beginRead("file")
	book.recordRead("file", receipt{strings.Repeat("f", 64), 4, 6}, second)
	ranges = book.Receipts["file"]
	if len(ranges) != 1 || ranges[0].Start != 4 || ranges[0].End != 6 || ranges[0].Version != strings.Repeat("f", 64) {
		t.Fatalf("new version %+v", ranges)
	}
	// A mutation starts a new generation; an old read event cannot record into it.
	_, newEvent := book.beginMutation("file")
	if newEvent == event {
		t.Fatal("mutation reused event")
	}
	book.recordRead("file", receipt{version, 1, 1}, event)
	if len(book.Receipts["file"]) != 0 {
		t.Fatal("stale event recorded")
	}
	book.recordRead("file", receipt{version, 1, 1}, newEvent)
	if len(book.Receipts["file"]) != 1 || book.Receipts["file"][0].Version != version {
		t.Fatal("current event not recorded")
	}
}

func TestSleepPollingRules(t *testing.T) {
	for _, command := range []string{
		"sleep 115; test -f .ouro/runs/x/.complete",
		"sleep 60",
		"sleep 2m",
		"sleep 1; pgrep foo",
		"FOO=bar sleep 60 && true",
		"sleep 1 || ps -p 42",
		"sleep 1\nls .ouro/runs",
		"sleep 1; tail -f run.log",
	} {
		if !sleepPollingDenied(command) {
			t.Errorf("%q accepted", command)
		}
	}
	for _, command := range []string{
		"sleep 2; retry",
		"sleep 1",
		"cargo test",
		"echo sleep 60",
		"sleep 30; cargo check",
		"sleep 2; cargo test 2>&1 | tail -20",
	} {
		if sleepPollingDenied(command) {
			t.Errorf("%q rejected", command)
		}
	}
}
