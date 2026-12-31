package sandbox

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func sandboxRun(t *testing.T, environment Environment, command string) string {
	t.Helper()
	output, err := exec1(environment, shellOp(command))
	if err != nil {
		t.Fatal(err)
	}
	return output.Stdout
}

func lines(t *testing.T, got string, want ...string) {
	t.Helper()
	if got != strings.Join(want, "\n")+"\n" {
		t.Errorf("got %q, want %q", got, want)
	}
}

func TestSandboxDenyRules(t *testing.T) {
	workspace, profile := fixture(t)
	extra := strings.TrimSuffix(workspace, "/work") + "/extra"
	testutil.Check(t, os.MkdirAll(extra+"/private", 0o700))
	testutil.Check(t, os.MkdirAll(extra+"/.git/hooks", 0o700))
	write(t, extra+"/private/key", "EXTRAKEY", 0o600)
	write(t, workspace+"/id.secret", "NAMED", 0o600)
	write(t, workspace+"/keep.txt", "KEEP", 0o600)
	rules := policy.DenyPaths{
		DenyRead:  []string{"**/*.secret", extra + "/private/**"},
		DenyWrite: []string{workspace + "/keep.txt", workspace + "/missing/**"},
	}
	profile.DenyPaths = &rules
	profile.DenyHome = os.Getenv("HOME")
	profile.WritableRoots = []string{extra}
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment,
		"cat id.secret "+extra+"/private/key; cat keep.txt; echo; "+
			"(echo x >keep.txt) || echo KEPT; echo y >new && cat new; "+
			"(echo x >"+extra+"/.git/hooks/h) || echo HOOK; "+
			"echo z >"+extra+"/ok && cat "+extra+"/ok"),
		"KEEP", "KEPT", "y", "HOOK", "z")

	for i := range maxDenyMasks + 1 {
		write(t, fmt.Sprintf("%s/%d.secret", workspace, i), "x", 0o600)
	}
	backend := NewBubblewrapBackend(os.Args[0])
	if _, err := backend.Create(context.Background(), profile); !errors.Is(err, ErrDenied) || !strings.Contains(err.Error(), "deny-path masks exceed") {
		t.Error("mask limit", err)
	}
	if err := backend.SetScanLimit(3); err != nil {
		t.Fatal(err)
	}
	if _, err := backend.Create(context.Background(), profile); !errors.Is(err, ErrDenied) || !strings.Contains(err.Error(), "secret-path scan exceeds 3") {
		t.Error("scan limit", err)
	}
	if backend.SetScanLimit(0) == nil {
		t.Error("accepted no scan")
	}
}

func TestSandboxReadOnlyHome(t *testing.T) {
	workspace, profile := fixture(t)
	root := strings.TrimSuffix(workspace, "/work")
	home := os.Getenv("HOME")
	// The sandbox builds /tmp itself, so the home must be elsewhere.
	backend := NewBubblewrapBackend(os.Args[0])
	profile.ReadOnlyHome = true
	if strings.HasPrefix(home, "/tmp/") {
		if _, err := backend.Create(context.Background(), profile); err == nil || !strings.Contains(err.Error(), "lies below /tmp") {
			t.Error("reserved home", err)
		}
	}
	base, err := os.MkdirTemp(".", "home-test-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(base)) })
	real, err := canonical(base)
	if err != nil {
		t.Fatal(err)
	}
	home = real + "/home"
	link := real + "/link"
	testutil.Check(t, os.MkdirAll(home+"/.ssh", 0o700))
	testutil.Check(t, os.MkdirAll(home+"/project", 0o700))
	testutil.Check(t, os.Symlink(home, link))
	write(t, home+"/.ssh/id_rsa", "HOSTKEY", 0o600)
	write(t, home+"/.netrc", "NETRC", 0o600)
	write(t, home+"/notes", "NOTES", 0o600)
	t.Setenv("HOME", link)
	profile.DenyPaths = &policy.DenyPaths{}
	profile.WritableRoots = []string{home + "/project"}
	profile.ReadOnlyRoots = []string{root + "/scratch"}
	write(t, root+"/scratch/ref", "REF", 0o600)
	environment := create(t, "bubblewrap", profile)
	lines(t, sandboxRun(t, environment,
		"echo $HOME; cat ~/.ssh/id_rsa ~/.netrc; cat ~/notes; echo; cat "+link+"/notes; echo; "+
			"(echo x >~/notes) || echo RO; echo p >~/project/f && cat "+home+"/project/f; "+
			"cat "+root+"/scratch/ref; echo; (echo x >"+root+"/scratch/ref) || echo RO"),
		home, "NOTES", "NOTES", "RO", "p", "REF", "RO")
	output, err := exec1(environment, Operation{Kind: OpRead, Path: link + "/notes", Offset: 1, Limit: 5})
	if err != nil || !strings.Contains(output.Stdout, "NOTES") {
		t.Errorf("%q %v", output.Stdout, err)
	}
}

func TestToolchains(t *testing.T) {
	root, err := canonical(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	home := root + "/home"
	workspace := root + "/work"
	for _, directory := range []string{home + "/go/bin", home + "/go/src/runtime", home + "/go/pkg/tool", workspace + "/bin", home + "/.ssh/bin", home + "/.rustup/toolchains"} {
		testutil.Check(t, os.MkdirAll(directory, 0o700))
	}
	write(t, home+"/go/bin/go", "#!/bin/sh\n", 0o700)
	write(t, workspace+"/bin/node", "#!/bin/sh\n", 0o700)
	write(t, home+"/.ssh/bin/uv", "#!/bin/sh\n", 0o700)
	write(t, home+"/.rustup/settings.toml", "default_toolchain = \"stable-x\"\n", 0o600)
	environment := map[string]string{"HOME": home, "PATH": workspace + "/bin:" + home + "/.ssh/bin:" + home + "/go/bin"}
	found, err := discoverToolchains(workspace, nil, func(key string) string { return environment[key] })
	if err != nil {
		t.Fatal(err)
	}
	if found.environment["GOROOT"] != home+"/go" || found.aliases["go"] != home+"/go/bin/go" || found.rustupDefault != "stable-x" {
		t.Errorf("%+v", found)
	}
	// Commands in the workspace or in a secret directory are not mounted.
	for _, name := range []string{"node", "uv"} {
		if _, ok := found.aliases[name]; ok {
			t.Error("trusted", name)
		}
	}
	trusted := trust{home: home, workspace: workspace}
	for _, path := range []string{"/", "/tmp", home, home + "/.cargo", root, workspace + "/x", "/etc/x", home + "/.aws/x", "rel", "/opt/../etc"} {
		if trusted.allows(path) {
			t.Error("allowed", path)
		}
	}
}

func TestFakeAndTiming(t *testing.T) {
	fake := &FakeEnvironment{Outputs: []Output{{Stdout: "a"}}}
	if fake.Shutdown() == nil {
		t.Error("unused output")
	}
	if output, err := exec1(fake, shellOp("x")); err != nil || output.Stdout != "a" {
		t.Error(output, err)
	}
	if _, err := exec1(fake, shellOp("y")); err == nil || len(fake.Operations()) != 2 || fake.Shutdown() != nil {
		t.Error("fixture", err)
	}
	if _, on := TimingReport(); on != (os.Getenv("SPORE_UI_TIMING") == "1") {
		t.Error("timing")
	}
}

// Set SPORE_TEST_IMAGE to a local Linux image to run this test with Docker.
// The test program must be static, so build it with CGO_ENABLED=0.
func TestDockerSandbox(t *testing.T) {
	image := os.Getenv("SPORE_TEST_IMAGE")
	if image == "" {
		t.Skip("SPORE_TEST_IMAGE is not set")
	}
	workspace, profile := fixture(t)
	profile.Limits = Limits{MemoryBytes: 512 * mib, CPUCores: 1}
	backend := NewBubblewrapBackend(os.Args[0])
	if err := backend.SetContainer("docker", image); err != nil {
		t.Fatal(err)
	}
	environment, err := backend.Create(context.Background(), profile)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, environment.Shutdown)
	outside := strings.TrimSuffix(workspace, "/work") + "/outside"
	lines(t, sandboxRun(t, environment,
		"cat sub/.env "+outside+"; test ! -S /var/run/docker.sock && echo NOSOCKET; printf f >file && cat file; echo; "+
			"(printf no >"+outside+") || echo KEPT"),
		"NOSOCKET", "f", "KEPT")
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		for _, err := os.Stat(workspace + "/started"); err != nil && ctx.Err() == nil; _, err = os.Stat(workspace + "/started") {
			time.Sleep(10 * time.Millisecond)
		}
		cancel()
	}()
	if _, err := environment.Execute(ctx, shellOp("touch started; sleep 30")); !errors.Is(err, ErrCancelled) {
		t.Error("cancel", err)
	}
	names, err := exec.Command("/usr/bin/docker", "--host", "unix:///var/run/docker.sock", "container", "ls", "--all",
		"--filter", fmt.Sprintf("name=spore-%d-", os.Getpid()), "--format", "{{.Names}}").Output()
	if err != nil || len(names) != 0 {
		t.Errorf("container remains: %q %v", names, err)
	}
}
