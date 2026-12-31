//go:build unix

package sandbox

import (
	"context"
	"errors"
	"io"
	"net"
	"os"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestGroupListenersReadProc(t *testing.T) {
	const header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
	row := func(local, state string, inode int) string {
		return "   0: " + local + " 00000000:0000 " + state + " 00000000:00000000 00:00000000 00000000  1000        0 " + strconv.Itoa(inode) + " 1 0 100 0 0 10 0\n"
	}
	tree := func(table, rows string, group string, members ...string) string {
		root := t.TempDir()
		folder(t, root+"/net")
		put(t, root+"/net/"+table, header+rows)
		for _, member := range members {
			folder(t, root+"/"+member+"/fd")
			put(t, root+"/"+member+"/stat", member+" (cmd) S 1 "+group+" "+group+" 0 -1\n")
		}
		return root
	}
	link := func(target, path string) {
		if err := os.Symlink(target, path); err != nil {
			t.Fatal(err)
		}
	}
	if len(groupListenersIn(t.TempDir(), 1234)) != 0 || len(GroupListeners(0)) != 0 || len(GroupListeners(1)) != 0 {
		t.Error("a listener without /proc or a group")
	}
	root := tree("tcp", row("0100007F:18EB", "0A", 4242)+row("0100007F:1F90", "01", 4343), "500", "500", "600")
	link("socket:[4242]", root+"/500/fd/3")
	link("socket:[4242]", root+"/600/fd/5")
	if got := groupListenersIn(root, 500); !slices.Equal(got, []uint16{6379}) {
		t.Error("child socket", got)
	}
	if got := groupListenersIn(root, 600); len(got) != 0 {
		t.Error("another group", got)
	}
	root = tree("tcp", row("0100007F:0FA0", "0A", 4242), "500", "500")
	link("/run/app.sock", root+"/500/fd/3")
	link("socket:[9999]", root+"/500/fd/4")
	if got := groupListenersIn(root, 500); len(got) != 0 {
		t.Error("unix socket or unknown inode", got)
	}
	root = tree("tcp6", row("00000000000000000000000000000000:18EB", "0A", 5151), "700", "700")
	link("socket:[5151]", root+"/700/fd/3")
	if got := groupListenersIn(root, 700); !slices.Equal(got, []uint16{6379}) {
		t.Error("tcp6", got)
	}
}

// agentSocket listens on a short path, because socket paths have a small limit.
func agentSocket(t *testing.T) (string, net.Listener) {
	t.Helper()
	directory, err := os.MkdirTemp("/tmp", "agent")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(directory)) })
	if directory, err = canonical(directory); err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("unix", directory+"/agent.sock")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, listener) })
	return directory, listener
}

func TestSSHSocketValidation(t *testing.T) {
	agent, _ := agentSocket(t)
	socket := agent + "/agent.sock"
	workspace := t.TempDir()
	profile := Profile{Workspace: workspace}
	accept := func(want string) {
		t.Helper()
		if got, err := sshSocket(&profile); err != nil || got != want {
			t.Error(got, err)
		}
	}
	reject := func() {
		t.Helper()
		if got, err := sshSocket(&profile); err == nil {
			t.Error("accepted", profile.SSHAgent, got)
		}
	}
	link := func(target, path string) {
		if err := os.Symlink(target, path); err != nil {
			t.Fatal(err)
		}
	}
	accept("")
	profile.SSHAgent = socket
	accept(socket)
	link(socket, agent+"/alias.sock")
	profile.SSHAgent = agent + "/alias.sock"
	accept(socket)
	put(t, agent+"/regular", "not a socket")
	for _, invalid := range []string{"relative.sock", agent + "/missing", agent + "/regular", agent} {
		profile.SSHAgent = invalid
		reject()
	}
	profile = Profile{Workspace: agent, SSHAgent: socket}
	reject()
	profile = Profile{Workspace: workspace, ReadOnlyRoots: []string{agent}, SSHAgent: socket}
	reject()
	profile = Profile{Workspace: workspace, WritableRoots: []string{agent}, SSHAgent: socket}
	reject()
	link(agent, workspace+"/agent-root")
	profile.WritableRoots = []string{workspace + "/agent-root"}
	reject()
	// Only root can give a socket to another user.
	if os.Geteuid() == 0 {
		if err := os.Chown(socket, 65534, -1); err != nil {
			t.Fatal(err)
		}
		profile = Profile{Workspace: workspace, SSHAgent: socket}
		if _, err := sshSocket(&profile); err == nil || !strings.Contains(err.Error(), "owned") {
			t.Error(err)
		}
	}
}

func TestSSHAgentStartRefusals(t *testing.T) {
	agent, _ := agentSocket(t)
	check := func(backend *BubblewrapBackend, socket, want string) {
		t.Helper()
		_, err := backend.Create(context.Background(), Profile{Workspace: t.TempDir(), SSHAgent: socket})
		if !errors.Is(err, ErrDenied) || !strings.Contains(err.Error(), want) {
			t.Error(err)
		}
	}
	check(NewBubblewrapBackend("/not/a/worker"), agent+"/missing", "SSH agent")
	for _, engine := range []string{"docker", "podman"} {
		backend := NewBubblewrapBackend("/not/a/worker")
		if err := backend.SetContainer(engine, "local-image"); err != nil {
			t.Fatal(err)
		}
		check(backend, agent+"/agent.sock", "unsupported by Docker/Podman")
	}
}

func TestSandboxSSHAgentAnswers(t *testing.T) {
	agent, listener := agentSocket(t)
	answered := make(chan []byte, 1)
	go func() {
		connection, err := listener.Accept()
		if err != nil {
			return
		}
		defer testutil.Close(t, connection)
		request := make([]byte, 5)
		_, err = io.ReadFull(connection, request)
		testutil.Check(t, err)
		testutil.Write(t, connection, []byte{0, 0, 0, 5, 12, 0, 0, 0, 0})
		answered <- request
	}()
	workspace := t.TempDir()
	folder(t, workspace+"/.ssh")
	put(t, workspace+"/.ssh/id_ed25519", "fake private key")
	folder(t, agent+"/.ssh")
	put(t, agent+"/.ssh/known_hosts", "# omitted private comment\ngithub.com ssh-ed25519 YWJjZA==\n")
	for _, enabled := range []bool{false, true} {
		profile := Profile{Workspace: workspace, DenyHome: agent, SharedEnvironment: map[string]string{"SSH_AUTH_SOCK": "/injected.sock"}}
		command := `test -z "${SSH_AUTH_SOCK:-}" && test ! -e /run/spore-ssh-agent.sock && test ! -e /workspace/.ssh/id_ed25519 && test ! -e /etc/ssh/ssh_known_hosts`
		if enabled {
			profile.SSHAgent = agent + "/agent.sock"
			command = `test "$SSH_AUTH_SOCK" = /run/spore-ssh-agent.sock && test -S "$SSH_AUTH_SOCK" && test ! -e /workspace/.ssh/id_ed25519 && grep -q '^github.com ssh-ed25519 YWJjZA==$' /etc/ssh/ssh_known_hosts && ! grep -q 'private comment' /etc/ssh/ssh_known_hosts && ! touch /etc/ssh/ssh_known_hosts && { ssh-add -l; test "$?" = 1; }`
		}
		if output := sh(t, boxed(t, profile), command); output.ExitCode != 0 {
			t.Error(enabled, output)
		}
	}
	select {
	case request := <-answered:
		if !slices.Equal(request, []byte{0, 0, 0, 1, 11}) {
			t.Error(request)
		}
	case <-time.After(5 * time.Second):
		t.Error("no identity request")
	}
}

func checkManagedDeadline(t *testing.T, environment Environment) {
	t.Helper()
	output, err := exec1(environment, Operation{Kind: OpManagedShell, Command: "printf before; sleep 10", TimeoutMS: 100})
	if err != nil || output.ExitCode != 124 || output.Stdout != "before" || !strings.Contains(output.Stderr, "deadline") {
		t.Fatal(output, err)
	}
}

func TestManagedJobs(t *testing.T) {
	base := t.TempDir()
	home := base + "/trial-home"
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir(), Home: home})
	checkManagedDeadline(t, environment)
	job := func(command string, timeout uint64) (Output, error) {
		return exec1(environment, Operation{Kind: OpManagedShell, Command: command, TimeoutMS: timeout})
	}
	output, err := job(`printf 'HEAD-MARK\n'; head -c 200000 /dev/zero | tr '\0' x; printf '\nTAIL-MARK-END\n'`, 1000)
	if err != nil || output.ExitCode != 0 || !output.Truncated || !strings.HasPrefix(output.Stdout, "HEAD-MARK\n") ||
		!strings.HasSuffix(output.Stdout, "TAIL-MARK-END\n") || !strings.Contains(output.Stdout, "[output truncated: first") ||
		len(output.Stdout) > 32768+128 || strings.Contains(output.Stdout, "Full output:") {
		t.Fatal(err, output.ExitCode, len(output.Stdout))
	}
	if output, err := job("true", 86_400_000); err != nil || output.ExitCode != 0 {
		t.Error(output, err)
	}
	if _, err := job("true", 86_400_001); !errors.Is(err, ErrDenied) || !strings.Contains(err.Error(), "1..86400000") {
		t.Error(err)
	}
	foreground := func(timeout uint64) (Output, error) {
		return exec1(environment, Operation{Kind: OpShell, Command: "true", TimeoutMS: timeout})
	}
	if output, err := foreground(MaxShellTimeoutMS); err != nil || output.ExitCode != 0 {
		t.Error(output, err)
	}
	if _, err := foreground(MaxShellTimeoutMS + 1); !errors.Is(err, ErrDenied) || !strings.Contains(err.Error(), "1..2147483647") {
		t.Error(err)
	}
	// The home of a job stays for a later command.
	if output, err := job(`printf job-write > "$HOME/job-marker"; cat "$HOME/job-marker"`, 1000); err != nil || output.Stdout != "job-write" {
		t.Error(output, err)
	}
	if contents(home+"/job-marker") != "job-write" {
		t.Error("no marker")
	}
	if output := sh(t, environment, `cat "$HOME/job-marker"`); output.Stdout != "job-write" {
		t.Error(output)
	}
}

func TestSandboxManagedJobs(t *testing.T) {
	environment := boxed(t, Profile{})
	checkManagedDeadline(t, environment)
	target := t.TempDir() + "/escaped"
	output, err := exec1(environment, Operation{Kind: OpManagedShell, Command: "printf secret > " + target, TimeoutMS: 1000})
	if _, statErr := os.Stat(target); err != nil || output.ExitCode == 0 || statErr == nil {
		t.Error(output, err)
	}

	home := homeBase(t)
	jobs := folder(t, home+"/.spore/jobs/session/live")
	put(t, home+"/.spore/control", "unchanged")
	environment = boxed(t, Profile{DenyHome: home, ReadOnlyHome: true})
	output, err = exec1(environment, Operation{Kind: OpManagedShell, Live: jobs + "/build", TimeoutMS: 2000,
		Command: `printf before; printf diagnostic >&2; if printf changed > "` + home + `/.spore/control" 2>/dev/null; then exit 42; fi; printf after`})
	if err != nil || output.ExitCode != 0 || output.Stdout != "beforeafter" || contents(jobs+"/build.stdout") != "beforeafter" ||
		!strings.HasPrefix(contents(jobs+"/build.stderr"), "diagnostic") || contents(home+"/.spore/control") != "unchanged" {
		t.Fatal(output, err)
	}
	output, err = exec1(environment, Operation{Kind: OpManagedShell, Live: jobs + "/timeout", Command: "printf retained; sleep 10", TimeoutMS: 100})
	if err != nil || output.ExitCode != 124 || contents(jobs+"/timeout.stdout") != "retained" {
		t.Error(output, err)
	}
}

func worker(t *testing.T, environment Environment, runtime Runtime) CodeSession {
	t.Helper()
	session, err := environment.CodeSession(runtime)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(session.Shutdown)
	return session
}

func TestPythonSessions(t *testing.T) {
	if _, err := os.Stat("/usr/bin/python3"); err != nil {
		t.Skip(err)
	}
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir(), AllowUnsandboxed: true})
	ctx := context.Background()
	first := worker(t, environment, RuntimePython)
	if first.Runtime() != RuntimePython {
		t.Fatal(first.Runtime())
	}
	if output, err := first.Run(ctx, "counter = 41", 10_000); err != nil || output.ExitCode != 0 {
		t.Fatal(output, err)
	}
	if output, err := first.Run(ctx, "counter += 1\nprint(counter)", 10_000); err != nil || strings.TrimSpace(output.Stdout) != "42" {
		t.Fatal(output, err)
	}
	first.Shutdown()
	clean := worker(t, environment, RuntimePython)
	if output, err := clean.Run(ctx, "print(counter)", 10_000); err != nil || !strings.Contains(output.Stderr, "NameError") {
		t.Error(output, err)
	}
	if _, err := clean.Run(ctx, "import sys\nsys.exit(3)", 10_000); err == nil || !strings.Contains(err.Error(), "exited") {
		t.Error(err)
	}
	if _, err := clean.Run(ctx, "print(1)", 10_000); err == nil {
		t.Error("a stopped worker ran code")
	}
	if _, err := worker(t, environment, RuntimePython).Run(ctx, "import time\ntime.sleep(30)", 200); err == nil || !strings.Contains(err.Error(), "deadline") {
		t.Error(err)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	bounded := worker(t, environment, RuntimePython)
	if _, err := bounded.Run(cancelled, "print(1)", 10_000); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	for code, timeout := range map[string]uint64{"   ": 1000, strings.Repeat("x", MaxCodeBytes+1): 1000, "print(1)": 0} {
		if _, err := bounded.Run(ctx, code, timeout); err == nil {
			t.Error("accepted", len(code), timeout)
		}
	}
	output, err := bounded.Run(ctx, "print('a' * "+strconv.Itoa(maxSessionOutput+1024)+")", 10_000)
	if err != nil || !output.Truncated || len(output.Stdout) > maxSessionOutput {
		t.Error(err, output.Truncated, len(output.Stdout))
	}
}

func TestCodeSessionBounds(t *testing.T) {
	for _, name := range []string{"sh", "python"} {
		if runtime, err := ParseRuntime(name); err != nil || string(runtime) != name {
			t.Error(name, err)
		}
	}
	for _, name := range []string{"", "bash", "node", "perl", "python3.13", "sh -c"} {
		if _, err := ParseRuntime(name); err == nil {
			t.Error("accepted", name)
		}
	}
	if ValidateCodeTimeout(0) == nil || ValidateCodeTimeout(60_000) != nil || ValidateCodeTimeout(60_001) == nil || ValidateCode("a\r\nb") == nil {
		t.Error("bounds")
	}
	environment := hostEnvironment(t, Profile{Workspace: t.TempDir()})
	if _, err := environment.CodeSession(RuntimeShell); err == nil || !strings.Contains(err.Error(), "need a sandbox") {
		t.Error(err)
	}
}

func TestSandboxCodeSession(t *testing.T) {
	root := t.TempDir()
	workspace := folder(t, root+"/work")
	put(t, root+"/host.txt", "HOST-SECRET")
	session := worker(t, boxed(t, Profile{Workspace: workspace}), RuntimePython)
	ctx := context.Background()
	if _, err := session.Run(ctx, "value = 5", 20_000); err != nil {
		t.Fatal(err)
	}
	output, err := session.Run(ctx, "print(value)\nopen('/workspace/inner.txt', 'w').write('x')\nprint(open('"+root+"/host.txt').read())", 20_000)
	if err != nil || !strings.Contains(output.Stdout, "5") || strings.Contains(output.Stdout, "HOST-SECRET") || !strings.Contains(output.Stderr, "Error") {
		t.Fatal(output, err)
	}
	if _, err := os.Stat(workspace + "/inner.txt"); err != nil {
		t.Error(err)
	}
	if _, err := session.Run(ctx, "open('/workspace/../escape.txt', 'w').write('x')", 20_000); err != nil {
		t.Error(err)
	}
	if _, err := os.Stat(root + "/escape.txt"); !errors.Is(err, syscall.ENOENT) {
		t.Error("wrote outside the workspace", err)
	}
}

func TestKnownHostsNeedsForwardingAndAFile(t *testing.T) {
	if _, found, err := knownHosts(&Profile{DenyHome: "/does/not/exist"}); found || err != nil {
		t.Error("forwarding is off", err)
	}
	home := t.TempDir()
	folder(t, home+"/.ssh/known_hosts")
	if _, _, err := knownHosts(&Profile{SSHAgent: "/agent.sock", DenyHome: home}); err == nil {
		t.Error("accepted a directory")
	}
}
