//go:build unix

package sandbox

import (
	"context"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

// position returns where the flag, the source and the target stand together.
func position(arguments []string, flag, source, target string) int {
	for index := range len(arguments) - 2 {
		if arguments[index] == flag && arguments[index+1] == source && arguments[index+2] == target {
			return index
		}
	}
	return -1
}

func builtMounts(t *testing.T, change func(*bubblewrapEnvironment), hidden ...deniedMask) (*bubblewrapEnvironment, []string) {
	t.Helper()
	e := &bubblewrapEnvironment{profile: Profile{Workspace: t.TempDir()}, output: t.TempDir()}
	change(e)
	return e, e.mountArguments("/empty", maskSet{hidden: hidden})
}

func TestMountArguments(t *testing.T) {
	resolver := []mountPair{{"/run/systemd/resolve/stub-resolv.conf", "/etc/resolv.conf"}, {"/etc/ssl", "/etc/ssl"}}
	for _, network := range []bool{true, false} {
		e, got := builtMounts(t, func(e *bubblewrapEnvironment) { e.profile.Network, e.resolver = network, resolver })
		share, unshare := slices.Index(got, "--share-net"), slices.Index(got, "--unshare-all")
		if (share > unshare) != network || (share >= 0) != network || unshare < 0 {
			t.Fatal(network, got)
		}
		for _, pair := range resolver {
			if (position(got, "--ro-bind", pair.source, pair.target) >= 0) != network {
				t.Fatal(network, pair, got)
			}
		}
		workspace := e.profile.Workspace
		if position(got, "--bind", workspace, "/workspace") < 0 || position(got, "--ro-bind", workspace, "/workspace") >= 0 {
			t.Fatal(got)
		}
		if at := slices.Index(got, "--tmpfs"); at < 0 || got[at+1] != "/tmp" || slices.Contains(got, "/home/agent") {
			t.Fatal(got)
		}
	}
	_, got := builtMounts(t, func(e *bubblewrapEnvironment) { e.sessionTmp = "/var/session/sandbox_Abc12345" })
	if position(got, "--bind", "/var/session/sandbox_Abc12345", "/tmp") < 0 || slices.Contains(got, "--tmpfs") {
		t.Fatal(got)
	}
}

func TestSessionTmpNeedsAPlainSessionID(t *testing.T) {
	for _, profile := range []Profile{{}, {Scratch: "/state/shell/.tmpAb12"}, {Scratch: "/state/shell/has space"}, {Scratch: "/state/shell/a.b"}, {Scratch: "/state/shell/x\x7fy"}} {
		if path, err := privateSessionTmp(&profile); path != "" || err != nil {
			t.Fatal(profile.Scratch, path, err)
		}
	}
}

func TestReadOnlyHomeMounts(t *testing.T) {
	home := t.TempDir()
	for _, directory := range []string{".ssh", ".spore/auth", ".spore/sessions", "Projects/app"} {
		if err := os.MkdirAll(filepath.Join(home, directory), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	put(t, filepath.Join(home, ".npmrc"), "token\n")
	masks := presentMasks(home, homeSecrets, home)
	find := func(name string, directory bool) bool {
		return slices.Contains(masks, deniedMask{filepath.Join(home, name), directory})
	}
	if !find(".ssh", true) || !find(".spore/auth", true) || !find(".npmrc", false) || find(".spore", true) || find(".spore/sessions", true) {
		t.Fatal(masks)
	}
	workspace, writable := filepath.Join(home, "Projects/app"), filepath.Join(home, "Projects")
	e, got := builtMounts(t, func(e *bubblewrapEnvironment) {
		e.profile = Profile{Workspace: workspace, WritableRoots: []string{writable}, ReadOnlyHome: true, DenyHome: home}
		e.home, e.homeName = home, home
	}, masks...)
	if e.sandboxHome() != home || slices.Contains(got, "/home/agent") {
		t.Fatal(got)
	}
	at := position(got, "--ro-bind", home, home)
	for _, below := range []string{workspace, writable} {
		if bound := position(got, "--bind", below, below); at < 0 || bound <= at {
			t.Fatal("the home must come first", at, bound, got)
		}
	}
	if position(got, "--bind", workspace, "/workspace") < 0 {
		t.Fatal(got)
	}
	for _, mask := range masks {
		if position(got, "--ro-bind", maskSource(mask, "/empty"), mask.path) < 0 {
			t.Fatal("no mask", mask, got)
		}
	}
}

func TestHomePathValidation(t *testing.T) {
	for home, want := range map[string]string{
		"relative/home": "absolute", "": "absolute", "/": "non-root", "/tmp": "below /tmp", "/tmp/user": "below /tmp",
		"/output/home": "below /output", "/workspace": "below /workspace", "/references/0": "below /references", "/usr/local/home": "below /usr",
		"/etc/home": "below /etc", "/proc/1": "below /proc", "/dev/shm/user": "below /dev", "/run/user/1000": "below /run",
	} {
		if err := validateHomePath(home); err == nil || !strings.Contains(err.Error(), want) {
			t.Error(home, err)
		}
	}
	for _, home := range []string{"/home/user", "/var/home/user", "/root", "/Users/me", "/tmpfs/user"} {
		if err := validateHomePath(home); err != nil {
			t.Error(home, err)
		}
	}
}

func TestSSHAgentAddsOnlyTheSocket(t *testing.T) {
	directory, err := os.MkdirTemp("/tmp", "agent")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(directory); err != nil {
			t.Error(err)
		}
	})
	socket := filepath.Join(directory, "agent.sock")
	listener, err := net.Listen("unix", socket)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := listener.Close(); err != nil {
			t.Error(err)
		}
	})
	e := &bubblewrapEnvironment{profile: Profile{Workspace: t.TempDir(), DenyHome: t.TempDir()}}
	if arguments, hosts, err := e.sshArguments(); len(arguments) != 0 || hosts != nil || err != nil {
		t.Fatal(arguments, err)
	}
	e.profile.SSHAgent = socket
	arguments, hosts, err := e.sshArguments()
	if err != nil || hosts != nil || !slices.Equal(arguments, []string{"--ro-bind", socket, sandboxSSHSocket, "--setenv", "SSH_AUTH_SOCK", sandboxSSHSocket}) {
		t.Fatal(arguments, err)
	}
	t.Run("known hosts snapshot", func(t *testing.T) {
		if err := os.Mkdir(filepath.Join(e.profile.DenyHome, ".ssh"), 0o700); err != nil {
			t.Fatal(err)
		}
		put(t, filepath.Join(e.profile.DenyHome, ".ssh/known_hosts"), "host ssh-ed25519 YWJj comment\n")
		arguments, hosts, err := e.sshArguments()
		if err != nil || hosts == nil {
			t.Fatal(arguments, hosts, err)
		}
		t.Cleanup(func() {
			if err := hosts.Close(); err != nil {
				t.Error(err)
			}
		})
		if position(arguments, "--ro-bind-data", "3", "/etc/ssh/ssh_known_hosts") < 0 {
			t.Fatal("missing known-hosts descriptor", arguments)
		}
		if _, err := os.Stat(hosts.Name()); !errors.Is(err, os.ErrNotExist) {
			t.Fatal("snapshot must be unlinked", err)
		}
		data, err := io.ReadAll(hosts)
		if err != nil || string(data) != "host ssh-ed25519 YWJj\n" {
			t.Fatal("snapshot must be rewound and contain only public host keys", string(data), err)
		}
	})
}

func TestResolverPathsSelectTheCertificateStore(t *testing.T) {
	paths := resolverPaths()
	for _, target := range []string{"/etc/ssl", "/etc/ca-certificates", "/usr/share/ca-certificates"} {
		if isDirectory(target) && !slices.ContainsFunc(paths, func(p mountPair) bool { return p.target == target }) {
			t.Error("not mounted", target)
		}
	}
}

func TestParentWriteDenialCoversTheWorkspaceAlias(t *testing.T) {
	parent := t.TempDir()
	workspace := filepath.Join(parent, "project")
	if err := os.Mkdir(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	var masks maskSet
	if err := masks.apply(policy.DenyPaths{DenyWrite: []string{parent}}, parent, workspace, "/workspace"); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(masks.readOnly, []readOnlyMask{{workspace, "/workspace"}}) || len(masks.hidden) != 0 {
		t.Fatal(masks)
	}
}

func TestDirectoryScanCache(t *testing.T) {
	root := t.TempDir()
	nested := filepath.Join(root, "nested")
	if err := os.Mkdir(nested, 0o700); err != nil {
		t.Fatal(err)
	}
	put(t, filepath.Join(nested, "ordinary"), "safe")
	// A directory is cached only after its last change is old enough.
	time.Sleep(dirCacheMinimumAge + 100*time.Millisecond)
	names := denyNamePatterns(policy.DefaultDenyPaths())
	scan := func() ([]deniedMask, int) {
		s := scanner{names: names, limit: 10}
		if err := s.scan(root, "/workspace"); err != nil {
			t.Fatal(err)
		}
		return s.masks, s.count
	}
	if masks, count := scan(); len(masks) != 0 || count != 2 {
		t.Fatal(masks, count)
	}
	dirCacheMu.Lock()
	_, cached := dirCache[dirKey{nested, strings.Join(names.keys, "\x00")}]
	dirCacheMu.Unlock()
	if !cached {
		t.Fatal("the directory was not cached")
	}
	// A cached directory counts its entries against the limit.
	if _, count := scan(); count != 2 {
		t.Fatal(count)
	}
	// The next scan takes an unchanged directory from the cache.
	key := dirKey{nested, strings.Join(names.keys, "\x00")}
	dirCacheMu.Lock()
	real := dirCache[key]
	planted := real
	planted.children = []dirChild{{name: "cached", mask: true}}
	dirCache[key] = planted
	dirCacheMu.Unlock()
	if masks, _ := scan(); !slices.Equal(masks, []deniedMask{{"/workspace/nested/cached", false}}) {
		t.Fatal("the directory was read again", masks)
	}
	dirCacheMu.Lock()
	dirCache[key] = real
	dirCacheMu.Unlock()
	put(t, filepath.Join(nested, ".env"), "secret")
	if masks, _ := scan(); !slices.Equal(masks, []deniedMask{{"/workspace/nested/.env", false}}) {
		t.Fatal(masks)
	}
}

func TestInstallationScanMasksCredentials(t *testing.T) {
	root := t.TempDir()
	for _, name := range []string{"npmrc", "pip.conf", "pip.ini", ".pypirc", ".git-credentials", "package.json"} {
		put(t, filepath.Join(root, name), "fake credential")
	}
	s := scanner{limit: 10}
	if err := s.scan(root, "/tools"); err != nil {
		t.Fatal(err)
	}
	if s.count != 6 || len(s.masks) != 5 || slices.ContainsFunc(s.masks, func(m deniedMask) bool { return strings.HasSuffix(m.path, "package.json") }) {
		t.Fatal(s.count, s.masks)
	}
}

func TestScratchGuardsStopTheirWatchers(t *testing.T) {
	root := t.TempDir()
	before := runtime.NumGoroutine()
	ctx := context.Background()
	for range 32 {
		guard := startScratchGuard(ctx, 1<<40, []string{root}, time.Millisecond)
		if result, err := guard.finish(ctx, Output{Stdout: "kept"}, nil); err != nil || result.Stdout != "kept" || guard.ctx.Err() == nil {
			t.Fatal(result, err)
		}
	}
	for deadline := time.Now().Add(5 * time.Second); runtime.NumGoroutine() > before; time.Sleep(time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("watchers stayed", before, runtime.NumGoroutine())
		}
	}
	if ctx.Err() != nil {
		t.Fatal("the caller context changed")
	}
}

func TestResolverSourcesFollowLinks(t *testing.T) {
	root, err := os.MkdirTemp("/tmp", "resolver")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(root)) })
	if root, err = canonical(root); err != nil {
		t.Fatal(err)
	}
	path := func(name string) string { return filepath.Join(root, name) }
	put(t, path("resolv.conf"), "nameserver 127.0.0.53\n")
	if err := os.Mkdir(path("ssl"), 0o700); err != nil {
		t.Fatal(err)
	}
	for link, target := range map[string]string{"hosts": "resolv.conf", "ssl-link": "ssl", "broken": "missing"} {
		if err := os.Symlink(path(target), path(link)); err != nil {
			t.Fatal(err)
		}
	}
	listener, err := net.Listen("unix", path("socket"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, listener) })
	for _, test := range []struct {
		name      string
		directory bool
		want      string
	}{
		{"resolv.conf", false, "resolv.conf"}, {"hosts", false, "resolv.conf"}, {"ssl-link", true, "ssl"},
		{"missing", false, ""}, {"missing", true, ""}, {"broken", false, ""}, {"broken", true, ""},
		{"ssl", false, ""}, {"resolv.conf", true, ""}, {"socket", false, ""}, {"socket", true, ""},
	} {
		source, ok := resolvedAs(path(test.name), test.directory)
		if ok != (test.want != "") || ok && source != path(test.want) {
			t.Error(test.name, test.directory, source, ok)
		}
	}
}

// A container keeps its own temporary file system.
func TestContainerGetsNoSessionTmp(t *testing.T) {
	worker, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	scratch := filepath.Join(t.TempDir(), "sandbox_Abc12345")
	if err := os.Mkdir(scratch, 0o700); err != nil {
		t.Fatal(err)
	}
	if !ValidSessionID(filepath.Base(scratch)) {
		t.Fatal("the scratch name must be a session id")
	}
	backend := NewBubblewrapBackend(worker)
	backend.container = &containerRuntime{engine: "docker"}
	environment, err := backend.prepare(Profile{Workspace: t.TempDir(), Scratch: scratch})
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, environment.Shutdown)
	if environment.sessionTmp != "" {
		t.Fatal(environment.sessionTmp)
	}
}
