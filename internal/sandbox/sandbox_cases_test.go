//go:build unix

package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func boxed(t *testing.T, profile Profile) Environment {
	t.Helper()
	if profile.Workspace == "" {
		profile.Workspace = t.TempDir()
	}
	return create(t, "bubblewrap", profile)
}

// createError reports the refusal of a sandbox start.
func createError(t *testing.T, backend Backend, profile Profile) string {
	t.Helper()
	environment, err := backend.Create(context.Background(), profile)
	if err == nil {
		testutil.Check(t, environment.Shutdown())
		t.Fatal("the sandbox started")
	}
	return err.Error()
}

func sh(t *testing.T, environment Environment, command string) Output {
	t.Helper()
	output, err := exec1(environment, shellOp(command))
	if err != nil {
		t.Fatal(err)
	}
	return output
}

func said(t *testing.T, environment Environment, command, want string) {
	t.Helper()
	if output := sh(t, environment, command); strings.TrimSpace(output.Stdout) != want {
		t.Errorf("%s: %q %q", command, output.Stdout, output.Stderr)
	}
}

func refused(t *testing.T, environment Environment, operations ...Operation) {
	t.Helper()
	for _, operation := range operations {
		if output, err := exec1(environment, operation); err == nil {
			t.Error("allowed", operation.Kind, operation.Path, output.Stdout)
		}
	}
}

func folder(t *testing.T, path string) string {
	t.Helper()
	if err := os.MkdirAll(path, 0o700); err != nil {
		t.Fatal(err)
	}
	return path
}

// homeBase is a directory that is not below /tmp.
func homeBase(t *testing.T) string {
	t.Helper()
	base, err := os.MkdirTemp(".", "home-test-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(base)) })
	real, err := canonical(base)
	if err != nil {
		t.Fatal(err)
	}
	return real
}

func contents(path string) string {
	data, _ := os.ReadFile(path)
	return string(data)
}

func TestSandboxOutputRecovery(t *testing.T) {
	t.Parallel()
	workspace := t.TempDir()
	environment := boxed(t, Profile{Workspace: workspace})
	read := func(path string, offset int) string {
		output, err := exec1(environment, Operation{Kind: OpRead, Path: path, Offset: offset, Limit: 1})
		if err != nil {
			t.Fatal(err)
		}
		return output.Stdout
	}
	capture := func(text string) string {
		_, rest, found := strings.Cut(text, "Full output: ")
		if !found || !strings.HasPrefix(rest, "/output/spore-output-") {
			t.Fatal("no capture:", text)
		}
		return strings.Fields(rest)[0]
	}
	output := sh(t, environment, `for i in $(seq 1 3000); do printf 'stdout-%s\n' "$i"; printf 'stderr-%s\n' "$i" >&2; done; exit 7`)
	if !output.Truncated || output.ExitCode != 7 || strings.Contains(output.Stdout, "stdout-500\n") && strings.Contains(output.Stdout, "stdout-1500\n") {
		t.Fatal(output.ExitCode, output.Truncated)
	}
	path := capture(output.Stderr)
	if listing := read(path, 1); !strings.Contains(listing, "stderr") {
		t.Error(listing)
	}
	for _, stream := range []string{"stdout", "stderr"} {
		if text := read(path+"/"+stream, 1500); !strings.Contains(text, "1500: "+stream+"-1500") {
			t.Error(text)
		}
	}
	host, visible := environment.CaptureDirectory()
	kept := host + strings.TrimPrefix(path, visible)
	if info, err := os.Stat(kept); err != nil || info.Mode().Perm() != 0o700 || contents(kept+"/stdout") == "" {
		t.Error(info, err)
	}

	// A timeout keeps its output, and the command ran once.
	_, err := exec1(environment, Operation{Kind: OpShell, TimeoutMS: 200,
		Command: `printf 'once\n' >> counter; printf 'before-timeout\n'; printf 'diagnostic\n' >&2; sleep 10`})
	if err == nil || !strings.Contains(err.Error(), "command deadline exceeded") {
		t.Fatal(err)
	}
	late := capture(err.Error())
	if !strings.Contains(read(late+"/stdout", 1), "before-timeout") || !strings.Contains(read(late+"/stderr", 1), "diagnostic") ||
		contents(workspace+"/counter") != "once\n" {
		t.Error("timeout capture")
	}

	// A complete output keeps no capture.
	captures := func() int {
		found, _ := filepath.Glob(host + "/spore-output-*")
		return len(found)
	}
	before := captures()
	if small := sh(t, environment, "printf small"); small.Stdout != "small" || small.Truncated || strings.Contains(small.Stderr, "Full output:") || captures() != before {
		t.Error(small)
	}

	// No other session, host path or file tool can use a capture.
	other := boxed(t, Profile{Workspace: workspace})
	file := path + "/stdout"
	refused(t, other, Operation{Kind: OpRead, Path: file, Offset: 1, Limit: 1})
	if err := os.Symlink("/etc/passwd", host+"/escape"); err != nil {
		t.Fatal(err)
	}
	refused(t, environment,
		Operation{Kind: OpRead, Path: "/tmp/spore-output-unrelated/stdout", Offset: 1, Limit: 1},
		Operation{Kind: OpRead, Path: "/output/../tmp/spore-output-unrelated/stdout", Offset: 1, Limit: 1},
		Operation{Kind: OpRead, Path: "/output/escape", Offset: 1, Limit: 1},
		Operation{Kind: OpWrite, Path: file, Content: "overwrite"})
	if !strings.Contains(read(file, 3000), "3000: stdout-3000") {
		t.Error("the capture changed")
	}
	testutil.Check(t, environment.Shutdown())
	if _, err := os.Stat(host); err == nil {
		t.Error("the capture stays after shutdown")
	}
}

func TestSandboxLargeRequests(t *testing.T) {
	t.Parallel()
	workspace := t.TempDir()
	environment := boxed(t, Profile{Workspace: workspace})
	content := strings.Repeat("padding\n", 400_000) + "\nneedle\n"
	if _, err := exec1(environment, Operation{Kind: OpWrite, Path: "large.md", Content: content}); err != nil || contents(workspace+"/large.md") != content {
		t.Fatal(err)
	}
	read, err := exec1(environment, Operation{Kind: OpRead, Path: "large.md", Offset: 400_002, Limit: 1})
	if err != nil || !strings.HasSuffix(read.Stdout, "400002: needle\n") {
		t.Fatal(read.Stdout, err)
	}
	version, _, _ := strings.Cut(strings.TrimPrefix(read.Stdout, "Version: "), "\n")
	edit := Operation{Kind: OpVerifiedEdit, Path: "large.md", OldText: "needle", NewText: strings.Repeat("x", 2<<20+1),
		ExpectedSHA256: version, ReadStart: 400_002, ReadEnd: 400_002}
	if _, err := exec1(environment, edit); err != nil || len(contents(workspace+"/large.md")) <= len(content) {
		t.Fatal(err)
	}
	output, err := exec1(environment, Operation{Kind: OpShell,
		Command: `head -c 9437184 /dev/zero | tr '\000' x; printf '\nfinished\n'; printf once > marker`})
	if err != nil || output.ExitCode != 0 || !strings.HasSuffix(output.Stdout, "finished\n") || !output.Truncated || contents(workspace+"/marker") != "once" {
		t.Fatal(err, output.ExitCode, output.Truncated)
	}
	_, rest, _ := strings.Cut(output.Stderr, "Full output: ")
	host, visible := environment.CaptureDirectory()
	if info, err := os.Stat(host + strings.TrimPrefix(strings.Fields(rest)[0], visible) + "/stdout"); err != nil || info.Size() <= 8<<20 {
		t.Fatal(info, err)
	}
}

func TestSandboxConfinesAndShares(t *testing.T) {
	t.Parallel()
	root, outside, references := t.TempDir(), t.TempDir(), t.TempDir()
	put(t, root+"/.env", "secret")
	put(t, root+"/note.txt", "alpha")
	put(t, outside+"/secret", "outside-secret")
	put(t, references+"/code", "reference")
	if err := os.Symlink(outside+"/secret", root+"/escape"); err != nil {
		t.Fatal(err)
	}
	environment := boxed(t, Profile{Workspace: root, ReadOnlyRoots: []string{references},
		SharedEnvironment: map[string]string{"SONAR_TOKEN": "test-token"}})
	if isolation := environment.Isolation(); !isolation.Filesystem || !isolation.Network {
		t.Error(isolation)
	}
	said(t, environment, `printf '%s' "$SONAR_TOKEN"`, "test-token")
	said(t, environment, "test ! -r "+outside+"/secret && test ! -r escape && test ! -s .env && printf safe", "safe")
	said(t, environment, "cat "+root+"/note.txt && printf x > "+root+"/made", "alpha")
	if output, err := exec1(environment, Operation{Kind: OpRead, Path: root + "/note.txt", Offset: 1, Limit: 10}); err != nil || !strings.Contains(output.Stdout, "alpha") {
		t.Error(output.Stdout, err)
	}
	if _, err := exec1(environment, Operation{Kind: OpWrite, Path: "created", Content: "ok"}); err != nil {
		t.Error(err)
	}
	refused(t, environment, Operation{Kind: OpRead, Path: outside + "/secret", Offset: 1, Limit: 1},
		Operation{Kind: OpWrite, Path: "escape", Content: "bad"})
	if output := sh(t, environment, "cat /references/0/code; echo bad > /references/0/code"); output.ExitCode == 0 || !strings.Contains(output.Stdout, "reference") {
		t.Error(output)
	}
	namespace, err := os.Readlink("/proc/self/ns/net")
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.TrimSpace(sh(t, environment, "readlink /proc/self/ns/net").Stdout); got == namespace {
		t.Error("the host network is shared")
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, listener)
	port := strconv.Itoa(listener.Addr().(*net.TCPAddr).Port)
	if output := sh(t, environment, "echo x >/dev/tcp/127.0.0.1/"+port); output.ExitCode == 0 {
		t.Error("the host listener was reached")
	}
	if contents(references+"/code") != "reference" || contents(outside+"/secret") != "outside-secret" || contents(root+"/created") != "ok" || contents(root+"/made") != "x" {
		t.Error("host files")
	}
}

func TestSandboxToolchainsAreReadOnly(t *testing.T) {
	t.Parallel()
	environment := boxed(t, Profile{})
	tested := 0
	for _, tool := range [][2]string{{"python3", "--version"}, {"go", "version"}, {"cargo", "--version"}, {"node", "--version"}, {"tsc", "--version"}, {"ouro", "version"}} {
		if _, err := exec.LookPath(tool[0]); err != nil {
			continue
		}
		output := sh(t, environment, tool[0]+" "+tool[1]+` && test ! -w "$(readlink -f "$(command -v `+tool[0]+`)")"`)
		if output.ExitCode != 0 {
			t.Error(tool[0], output)
		}
		tested++
	}
	if tested == 0 {
		t.Fatal("no toolchain")
	}
	if output := sh(t, environment, `test "$HOME" = /output/home && test -z "${OPENAI_API_KEY+x}" && test "$CARGO_HOME" = /output/toolchains/cargo && touch "$CARGO_HOME/private-cache"`); output.ExitCode != 0 {
		t.Error(output)
	}
}

func TestSandboxScanBudget(t *testing.T) {
	t.Parallel()
	root := t.TempDir()
	folder(t, root+"/nested")
	put(t, root+"/nested/.env", "fake secret")
	put(t, root+"/ordinary", "safe")
	backend := NewBubblewrapBackend(os.Args[0])
	if backend.SetScanLimit(0) == nil || backend.SetScanLimit(1_000_001) == nil || backend.SetScanLimit(1) != nil {
		t.Fatal("scan limit range")
	}
	if text := createError(t, backend, Profile{Workspace: root}); !strings.Contains(text, "--sandbox-scan-limit") {
		t.Fatal(text)
	}
	environment := boxed(t, Profile{Workspace: root})
	said(t, environment, "test ! -s nested/.env && cat ordinary", "safe")
}

func TestSandboxHardDenials(t *testing.T) {
	t.Parallel()
	root, base := t.TempDir(), homeBase(t)
	home := folder(t, base+"/home")
	folder(t, home+"/.aws")
	folder(t, home+"/.spore")
	put(t, home+"/.aws/credentials", "aws secret")
	lists := home + "/.spore/path-permissions.json"
	put(t, lists, `{"version":1}`)
	put(t, root+"/open.txt", "open")
	profile := Profile{Workspace: root, ReadOnlyHome: true, DenyHome: home}
	environment := boxed(t, profile)
	// The missing .ssh adds no mount, and a denied directory is empty.
	said(t, environment, "test ! -e "+home+`/.ssh && test -z "$(ls -A `+home+`/.aws)" && echo ok`, "ok")
	said(t, environment, "cat "+lists+" && (printf x > "+lists+" 2>/dev/null || echo readonly)", `{"version":1}readonly`)

	folder(t, home+"/.ssh")
	put(t, home+"/.ssh/id_rsa", "PRIVATE-KEY-CONTENT")
	environment = boxed(t, profile)
	said(t, environment, `python3 -c "import os; open(os.path.join('`+home+`', '.ssh', 'id_' + 'rsa')).read()" 2>/dev/null || echo blocked`, "blocked")
	said(t, environment, "cat open.txt", "open")

	put(t, root+"/notes.txt", "DENIED-NOTES")
	profile.DenyPaths = &policy.DenyPaths{DenyRead: []string{"**/notes.txt"}}
	environment = boxed(t, profile)
	said(t, environment, "cat notes.txt 2>/dev/null || echo masked", "masked")
	said(t, environment, "printf created > fresh.txt && cat fresh.txt", "created")

	extra := t.TempDir()
	folder(t, extra+"/private")
	put(t, extra+"/private/key.pem", "PEM")
	put(t, extra+"/open.md", "open")
	profile.DenyPaths, profile.ReadOnlyRoots = nil, []string{extra}
	environment = boxed(t, profile)
	if output := sh(t, environment, "cat /references/0/private/key.pem 2>&1"); strings.Contains(output.Stdout, "PEM") {
		t.Error(output.Stdout)
	}
	said(t, environment, "cat /references/0/open.md", "open")

	// Each command reads the mask list again.
	profile.DenyPaths, profile.ReadOnlyRoots = &policy.DenyPaths{DenyRead: []string{"**/late.txt"}}, nil
	environment = boxed(t, profile)
	put(t, root+"/late.txt", "LATE-SECRET")
	if output := sh(t, environment, "cat late.txt 2>&1 || echo masked"); strings.Contains(output.Stdout, "LATE-SECRET") {
		t.Error(output.Stdout)
	}
}

func TestSandboxDownloadFolder(t *testing.T) {
	t.Parallel()
	root := t.TempDir()
	downloads := folder(t, root+"/.agent-work/downloads")
	put(t, downloads+"/payload.txt", "downloaded")
	put(t, downloads+"/existing.txt", "old")
	if err := os.WriteFile(downloads+"/run.sh", []byte("#!/bin/sh\nprintf EXECUTED\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/k6.tgz" {
			w.WriteHeader(http.StatusInternalServerError)
		}
		testutil.Write(t, w, "downloaded")
	}))
	defer server.Close()
	profile := Profile{Workspace: root, DownloadDir: downloads, Network: true, DenyPaths: &policy.DenyPaths{}}
	environment := boxed(t, profile)
	said(t, environment, "cat .agent-work/downloads/payload.txt", "downloaded")
	sh(t, environment, "printf new > .agent-work/downloads/new.txt; printf newer > .agent-work/downloads/existing.txt")
	if contents(downloads+"/new.txt") != "new" || contents(downloads+"/existing.txt") != "newer" {
		t.Error("the folder is not writable")
	}
	said(t, environment, "printf x > /proc/spore-download-escape 2>/dev/null || echo denied", "denied")
	said(t, environment, ".agent-work/downloads/run.sh 2>/dev/null || echo not-executable", "not-executable")
	// An interpreter still reads the file. The guard covers this case.
	said(t, environment, "sh .agent-work/downloads/run.sh", "EXECUTED")
	curl := "curl -fsS --noproxy '*' -o .agent-work/downloads/"
	if output := sh(t, environment, curl+"k6.tgz "+server.URL+"/k6.tgz"); output.ExitCode != 0 || contents(downloads+"/k6.tgz") != "downloaded" {
		t.Error(output)
	}
	if output := sh(t, environment, curl+"fail.tgz "+server.URL+"/fail.tgz"); output.ExitCode == 0 {
		t.Error(output)
	}
	if _, err := os.Stat(downloads + "/fail.tgz"); err == nil {
		t.Error("a failed download left a file")
	}
	profile.DownloadDir = root + "/missing/downloads"
	profile.Workspace = t.TempDir()
	if output := sh(t, boxed(t, profile), "printf x > .agent-work/downloads/x"); output.ExitCode == 0 || output.Stderr == "" {
		t.Error(output)
	}
}

func TestSandboxVisibleHome(t *testing.T) {
	base := homeBase(t)
	home := folder(t, base+"/user")
	projects := home + "/Projects"
	workspace := folder(t, projects+"/app")
	folder(t, home+"/.local/opt/tool/bin")
	tool := home + "/.local/opt/tool/bin/tool"
	if err := os.WriteFile(tool, []byte("#!/bin/sh\necho tool-ran\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	put(t, home+"/visible.txt", "home file")
	folder(t, projects+"/.git/hooks")
	put(t, projects+"/.git/config", "[core]\n")
	profile := Profile{Workspace: workspace, WritableRoots: []string{projects}, ReadOnlyHome: true, DenyHome: home}
	environment := boxed(t, profile)
	text := func(environment Environment, command string) string {
		output := sh(t, environment, command)
		return output.Stdout + output.Stderr
	}
	check := func(got string, want ...string) {
		t.Helper()
		for _, part := range want {
			if !strings.Contains(got, part) {
				t.Errorf("no %q in %q", part, got)
			}
		}
	}
	check(text(environment, "echo HOME=$HOME; ls ~/.local/opt; "+tool), "HOME="+home+"\n", "tool\n", "tool-ran")
	said(t, environment, "cat ~/visible.txt; echo; cat "+home+"/visible.txt; echo; test ~/visible.txt -ef "+home+"/visible.txt && echo same", "home file\nhome file\nsame")
	said(t, environment, "printf a > "+workspace+"/host.txt && printf b > /workspace/alias.txt && printf a > "+projects+"/root.txt && printf b > ~/Projects/tilde.txt && echo done", "done")
	for _, name := range []string{workspace + "/host.txt", workspace + "/alias.txt", projects + "/root.txt", projects + "/tilde.txt"} {
		if contents(name) == "" {
			t.Error("missing", name)
		}
	}
	check(text(environment, "printf x > "+home+"/stray.txt; echo first=$?; printf x > ~/other.txt; echo second=$?; mkdir "+home+"/newdir; echo third=$?"),
		"first=1", "second=1", "third=1", "Read-only file system")
	check(text(environment, "cat ~/Projects/.git/config 2>/dev/null; echo read=$?; printf x > ~/Projects/.git/config 2>/dev/null; echo write=$?; printf ok > ~/Projects/plain.txt && echo plain"),
		"read=1", "write=1", "plain\n")
	for _, name := range []string{home + "/stray.txt", home + "/other.txt"} {
		if _, err := os.Stat(name); err == nil {
			t.Error("the home was written", name)
		}
	}
	if contents(projects+"/.git/config") != "[core]\n" {
		t.Error("the git config changed")
	}

	with := profile
	with.ReadOnlyRoots = []string{home + "/.local/opt"}
	check(text(boxed(t, with), tool), "tool-ran")

	hidden := profile
	hidden.ReadOnlyHome = false
	environment = boxed(t, hidden)
	got := text(environment, "echo HOME=$HOME; ls ~/.local 2>&1; test -e /home/agent && echo agent-exists; printf ok > ~/Projects/private.txt && echo done")
	check(got, "HOME=/output/home", "done")
	if strings.Contains(got, "\ntool\n") || strings.Contains(got, "agent-exists") || contents(projects+"/private.txt") != "ok" {
		t.Error(got)
	}

	// The credential mask alone hides each secret, and so do the default rules.
	for _, directory := range []string{".ssh", ".aws", ".azure", ".config/gh", ".spore/auth", ".kube"} {
		folder(t, home+"/"+directory)
		put(t, home+"/"+directory+"/secret", "SECRET-VALUE")
	}
	for _, name := range []string{".npmrc", ".netrc", ".git-credentials", ".pypirc", ".kube/config"} {
		put(t, home+"/"+name, "SECRET-VALUE")
	}
	read := "cd " + home + " && cat .ssh/secret .aws/secret .azure/secret .config/gh/secret .spore/auth/secret .kube/config .npmrc .netrc .git-credentials .pypirc 2>&1; " +
		`python3 -c "import os; print(open(os.path.join(os.path.expanduser('~'), '.ssh', 'secret')).read())" 2>&1 | tail -1`
	bare := profile
	bare.DenyPaths = &policy.DenyPaths{}
	for _, each := range []Profile{bare, profile} {
		environment = boxed(t, each)
		if got := text(environment, read); strings.Contains(got, "SECRET-VALUE") {
			t.Error("a credential leaked", got)
		}
		said(t, environment, "cat "+home+"/visible.txt", "home file")
	}

	link := base + "/home-link"
	if err := os.Symlink(home, link); err != nil {
		t.Fatal(err)
	}
	linked := Profile{Workspace: link + "/Projects/app", WritableRoots: []string{link + "/Projects"}, ReadOnlyHome: true, DenyHome: link}
	got = text(boxed(t, linked), "echo HOME=$HOME; cat "+home+"/visible.txt; cat "+link+"/visible.txt; printf x > "+link+"/stray2.txt 2>/dev/null; echo write=$?")
	if strings.Count(got, "home file") != 2 || !strings.Contains(got, "write=1") {
		t.Error(got)
	}

	backend := NewBubblewrapBackend(os.Args[0])
	for refusedHome, want := range map[string]string{"/": "non-root", "relative/home": "absolute", "/tmp/some-home": "below /tmp",
		"/output/home": "below /output", "/workspace/home": "below /workspace", "/usr/share": "below /usr", "/etc/skel": "below /etc",
		"/proc/self": "below /proc", "/dev/shm": "below /dev"} {
		each := profile
		each.DenyHome = refusedHome
		if text := createError(t, backend, each); !strings.Contains(text, want) {
			t.Error(refusedHome, text)
		}
	}
	t.Setenv("HOME", "")
	testutil.Check(t, os.Unsetenv("HOME"))
	if text := createError(t, backend, Profile{Workspace: workspace, ReadOnlyHome: true}); !strings.Contains(text, "HOME is not set") {
		t.Error(text)
	}
}

func TestSandboxReferencePaths(t *testing.T) {
	t.Parallel()
	other, base := t.TempDir(), homeBase(t)
	workspace := folder(t, base+"/Projects/app")
	put(t, other+"/notes.txt", "other project")
	environment := boxed(t, Profile{Workspace: workspace, ReadOnlyRoots: []string{other}})
	said(t, environment, "cat "+other+"/notes.txt; printf x > "+other+"/new.txt 2>/dev/null; echo ' 'write=$?", "other project write=1")
	environment = boxed(t, Profile{Workspace: workspace, ReadOnlyRoots: []string{base + "/Projects"}})
	said(t, environment, "printf ok > /workspace/kept.txt && echo wrote", "wrote")
}

func TestSandboxWritableRootHooks(t *testing.T) {
	t.Parallel()
	other := t.TempDir()
	folder(t, other+"/.git/hooks")
	put(t, other+"/.git/hooks/pre-commit", "#!/bin/sh\n")
	put(t, other+"/.git/config", "[core]\n")
	environment := boxed(t, Profile{WritableRoots: []string{other}, DenyPaths: &policy.DenyPaths{}})
	said(t, environment, "printf project > "+other+"/src.txt && cat "+other+"/src.txt", "project")
	for _, name := range []string{".git/hooks/pre-commit", ".git/config"} {
		said(t, environment, "printf x > "+other+"/"+name+" 2>/dev/null || echo readonly", "readonly")
	}
	if contents(other+"/.git/hooks/pre-commit") != "#!/bin/sh\n" {
		t.Error("the hook changed")
	}
}

func TestSandboxDeadlines(t *testing.T) {
	t.Parallel()
	environment := boxed(t, Profile{})
	job := func(timeout uint64) (Output, error) {
		return exec1(environment, Operation{Kind: OpManagedShell, Command: "echo ran", TimeoutMS: timeout})
	}
	// Zero is a service without a deadline.
	for _, timeout := range []uint64{0, 1000, 3_596_000, 3_596_001, 3_600_000, 3_600_001, 86_400_000} {
		if output, err := job(timeout); err != nil || strings.TrimSpace(output.Stdout) != "ran" {
			t.Error(timeout, output, err)
		}
	}
	if _, err := job(86_400_001); err == nil || !strings.Contains(err.Error(), "1..86400000") || strings.Contains(err.Error(), "3600000") {
		t.Error(err)
	}
	foreground := func(timeout uint64) (Output, error) {
		return exec1(environment, Operation{Kind: OpShell, Command: "echo ran", TimeoutMS: timeout})
	}
	for _, timeout := range []uint64{0, MaxShellTimeoutMS} {
		if output, err := foreground(timeout); err != nil || strings.TrimSpace(output.Stdout) != "ran" {
			t.Error(timeout, output, err)
		}
	}
	if _, err := foreground(MaxShellTimeoutMS + 1); err == nil || !strings.Contains(err.Error(), "1..2147483647") {
		t.Error(err)
	}
}

func outputsIn(scratch string) []string {
	found, _ := filepath.Glob(scratch + "/spore-sandbox-output-*")
	return found
}

func TestSandboxOutputDirectoryOwnership(t *testing.T) {
	t.Parallel()
	scratch, outside := t.TempDir(), t.TempDir()
	put(t, outside+"/keep.txt", "keep")
	make := func() Environment { return boxed(t, Profile{Scratch: scratch}) }
	kept := make()
	said(t, kept, "printf data > /output/marker && cat /output/marker", "data")
	for range 3 {
		environment := make()
		testutil.Check(t, environment.Shutdown())
		if len(outputsIn(scratch)) != 1 {
			t.Fatal(outputsIn(scratch))
		}
	}
	said(t, kept, "echo alive", "alive")
	// A tree without write bits and a link are removed. The link is not followed.
	said(t, kept, "mkdir -p /output/ro/sub && printf x > /output/ro/sub/f && chmod 444 /output/ro/sub/f && chmod 555 /output/ro/sub /output/ro && echo made", "made")
	if err := os.Symlink(outside, outputsIn(scratch)[0]+"/link"); err != nil {
		t.Fatal(err)
	}
	testutil.Check(t, kept.Shutdown())
	if len(outputsIn(scratch)) != 0 || contents(outside+"/keep.txt") != "keep" {
		t.Error(outputsIn(scratch))
	}
}

// sessionBox starts a sandbox with a private /tmp below a temporary host base.
func sessionBox(t *testing.T, state, id string, limit uint64) Environment {
	t.Helper()
	return boxed(t, Profile{Scratch: state + "/shell/" + id, ScratchLimitMB: limit})
}

func hostTmp(t *testing.T) (host, state string) {
	t.Helper()
	host, state = t.TempDir(), t.TempDir()
	if filesystemOf(host) == kindRAM {
		t.Skip("the test directory is in memory")
	}
	t.Setenv(HostTmpVariable, host)
	return host, state
}

func TestSandboxPrivateTmp(t *testing.T) {
	host, state := hostTmp(t)
	put(t, host+"/host-secret.txt", "secret")
	directory := func(id string) string { return host + "/spore/sandbox_" + id }
	first, second := sessionBox(t, state, "Aaaaaaaa", 0), sessionBox(t, state, "Bbbbbbbb", 0)
	said(t, first, "printf one > /tmp/note && echo $TMPDIR", "/tmp")
	said(t, second, "ls /tmp | grep -c '^note$'; true", "0")
	listing := sh(t, first, "ls -A /tmp").Stdout
	for _, name := range strings.Fields(listing) {
		if name != ".spore-owner" && name != "note" && !strings.HasPrefix(name, "spore-output-") {
			t.Error("visible", name)
		}
	}
	if contents(directory("Aaaaaaaa")+"/note") != "one" || contents(directory("Bbbbbbbb")+"/note") != "" {
		t.Error("the sessions share /tmp")
	}
	for _, path := range []string{directory("Aaaaaaaa"), host + "/spore"} {
		if info, err := os.Stat(path); err != nil || info.Mode().Perm() != 0o700 {
			t.Error(path, err)
		}
	}
	// The directory stays for the next environment of the session.
	testutil.Check(t, first.Shutdown())
	said(t, sessionBox(t, state, "Aaaaaaaa", 0), "cat /tmp/note", "one")

	other := t.TempDir()
	t.Setenv(HostTmpVariable, other)
	elsewhere := t.TempDir()
	if err := os.Symlink(elsewhere, other+"/spore"); err != nil {
		t.Fatal(err)
	}
	text := createError(t, NewBubblewrapBackend(os.Args[0]), Profile{Workspace: t.TempDir(), Scratch: state + "/shell/Gggggggg"})
	if entries, _ := os.ReadDir(elsewhere); !strings.Contains(text, "symbolic link") || len(entries) != 0 {
		t.Error(text, entries)
	}

	// A host base in memory moves the directory below the state directory.
	if filesystemOf("/dev/shm") != kindRAM {
		t.Skip("no memory file system at /dev/shm")
	}
	memory, err := os.MkdirTemp("/dev/shm", "spore-sbx01-")
	if err != nil {
		t.Skip(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(memory)) })
	t.Setenv(HostTmpVariable, memory)
	sh(t, sessionBox(t, state, "Hhhhhhhh", 0), "printf big > /tmp/artifact")
	if _, err := os.Stat(memory + "/spore"); err == nil || contents(state+"/shell/tmp/sandbox_Hhhhhhhh/artifact") != "big" {
		t.Error("the data did not move to the state directory")
	}
}

func TestSandboxScratchLimit(t *testing.T) {
	host, state := hostTmp(t)
	fill := func(name string, megabytes int, then string) string {
		return "dd if=/dev/zero of=/tmp/" + name + " bs=1M count=" + strconv.Itoa(megabytes) + " 2>/dev/null; " + then
	}
	over := func(environment Environment, command string) string {
		t.Helper()
		_, err := environment.Execute(context.Background(), Operation{Kind: OpShell, Command: command, TimeoutMS: 60_000})
		if err == nil || !strings.Contains(err.Error(), "passed its limit") {
			t.Fatal(err)
		}
		return err.Error()
	}
	said(t, sessionBox(t, state, "Aaaaaaaa", 512), fill("small", 8, "echo done"), "done")
	said(t, sessionBox(t, state, "Cccccccc", 0), fill("fill", 200, "sleep 3; echo done"), "done")

	text := over(sessionBox(t, state, "Bbbbbbbb", 64), fill("fill", 200, "sleep 60; echo late"))
	if !strings.Contains(text, "sandbox_scratch_mb") || !strings.Contains(text, "sandbox_Bbbbbbbb") || regexp.MustCompile(`\bfill\b`).MatchString(text) {
		t.Error(text)
	}
	if info, err := os.Stat(host + "/spore/sandbox_Bbbbbbbb/fill"); err != nil || info.Size() < 64<<20 {
		t.Error("the data does not stay on disk", err)
	}
	// Two operations of one session share one limit.
	shared := sessionBox(t, state, "Dddddddd", 64)
	said(t, shared, fill("one", 40, "sleep 3; echo ok"), "ok")
	over(shared, fill("two", 40, "sleep 30; echo late"))

	// A cancellation by the caller stays a cancellation.
	environment := sessionBox(t, state, "Eeeeeeee", 64)
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(500*time.Millisecond, cancel)
	started := time.Now()
	if _, err := environment.Execute(ctx, shellOp("sleep 30; echo late")); !errors.Is(err, ErrCancelled) || time.Since(started) > 10*time.Second {
		t.Error(err)
	}
	said(t, environment, "echo again", "again")

	text = createError(t, NewBubblewrapBackend(os.Args[0]), Profile{Workspace: t.TempDir(), Scratch: state + "/shell/Ffffffff", ScratchLimitMB: 3})
	if !strings.Contains(text, "scratch limit") {
		t.Error(text)
	}
}

func TestContainerRuntimeNames(t *testing.T) {
	if _, err := newContainerRuntime("other", "image"); err == nil {
		t.Error("accepted other")
	}
	for _, image := range []string{"", "-option", "image;command", "image name", "image\nother"} {
		if _, err := newContainerRuntime("docker", image); err == nil {
			t.Error("accepted", image)
		}
	}
	if _, err := newContainerRuntime("podman", "registry.example/image:tag"); err != nil {
		t.Error(err)
	}
}

func TestRawReads(t *testing.T) {
	root, outside := t.TempDir(), t.TempDir()
	environment := hostEnvironment(t, Profile{Workspace: root})
	raw := func(path string) Operation { return Operation{Kind: OpReadRaw, Path: path} }
	refused(t, environment, raw("missing"), raw("."))
	for _, data := range []string{"\x00", "\xff", strings.Repeat("x", 1<<20+1)} {
		put(t, root+"/file", data)
		refused(t, environment, raw("file"))
	}
	put(t, outside+"/secret", "outside")
	if err := os.Symlink(outside+"/secret", root+"/link"); err != nil {
		t.Fatal(err)
	}
	refused(t, environment, raw("link"))
	var snapshot struct {
		Text    string `json:"text"`
		Version string `json:"version"`
		Lines   int    `json:"lines"`
		Plain   int    `json:"plain_lines"`
	}
	read := func(operation Operation) string {
		output, err := exec1(environment, operation)
		if err != nil || json.Unmarshal([]byte(output.Stdout), &snapshot) != nil || len(snapshot.Version) != 64 {
			t.Fatal(output.Stdout, err)
		}
		return output.Stdout
	}
	put(t, root+"/file", "zero\nfalse\n🦀\n")
	if text := read(raw("file")); snapshot.Text != "zero\nfalse\n🦀\n" || strings.Contains(text, "Read-Range:") {
		t.Error(text)
	}
	put(t, root+"/file", "head\n"+strings.Repeat("x", 800_000)+"\ntail\n")
	text := read(Operation{Kind: OpReadRawSlice, Path: "file", Offset: 1, Limit: 1})
	if snapshot.Text != "head" || snapshot.Lines != 4 || snapshot.Plain != 3 || len(text) >= 1024 {
		t.Error(text)
	}
	refused(t, environment, Operation{Kind: OpReadRawSlice, Path: "file", Offset: 99, Limit: 1})
}
