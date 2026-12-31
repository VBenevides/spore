package sandbox

import (
	"context"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func write(t *testing.T, path, content string, mode os.FileMode) {
	t.Helper()
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatal(err)
	}
}

func TestScratchMeasure(t *testing.T) {
	root := t.TempDir()
	outside := t.TempDir()
	write(t, outside+"/big", strings.Repeat("x", 4<<20), 0o600)
	write(t, root+"/file", strings.Repeat("x", 1_000_000), 0o600)
	used, complete := allocatedBytes([]string{root}, time.Second)
	if !complete || used < 1_000_000 || used > 1_100_000 {
		t.Error("blocks", used, complete)
	}
	sparse, err := os.Create(root + "/sparse")
	if err != nil {
		t.Fatal(err)
	}
	testutil.Check(t, sparse.Truncate(1<<30))
	testutil.Close(t, sparse)
	testutil.Check(t, os.Link(root+"/file", root+"/linked"))
	testutil.Check(t, os.Symlink(outside, root+"/link"))
	if again, _ := allocatedBytes([]string{root}, time.Second); again > used+16384 {
		t.Error("hole, hard link, or symbolic link counted", used, again)
	}
}

func TestScratchGuard(t *testing.T) {
	root := t.TempDir()
	ctx := context.Background()
	guard := startScratchGuard(ctx, 1<<20, []string{root}, 10*time.Millisecond)
	write(t, root+"/big", strings.Repeat("x", 2<<20), 0o600)
	select {
	case <-guard.ctx.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("the guard did not stop the operation")
	}
	_, err := guard.finish(ctx, Output{}, ErrCancelled)
	for _, part := range []string{root, "every 2 seconds", "sandbox_scratch_mb", "1.0 MiB"} {
		if err == nil || !strings.Contains(err.Error(), part) {
			t.Error("message", part, err)
		}
	}
	quiet := startScratchGuard(ctx, 0, []string{root}, time.Millisecond)
	if _, err := quiet.finish(ctx, Output{}, nil); err != nil {
		t.Error(err)
	}
	for megabytes, valid := range map[uint64]bool{0: true, MinScratchMB: true, MaxScratchMB: true, 1: false, MaxScratchMB + 1: false} {
		if (ValidateScratchLimit(megabytes) == nil) != valid {
			t.Error(megabytes)
		}
	}
}

func TestScratchOwner(t *testing.T) {
	root := t.TempDir()
	if ScratchOwnerState(root) != OwnerUnknown {
		t.Error("no marker")
	}
	if err := ClaimScratch(root); err != nil {
		t.Fatal(err)
	}
	if ScratchOwnerState(root) != OwnerLive {
		t.Error("own claim")
	}
	write(t, root+"/"+ScratchOwnerMarker, `{"pid":1,"start":18446744073709551615}`, 0o600)
	if ScratchOwnerState(root) != OwnerDead {
		t.Error("reused pid")
	}
	write(t, root+"/"+ScratchOwnerMarker, `{"pid":1}`, 0o600)
	if ScratchOwnerState(root) != OwnerUnknown {
		t.Error("damaged marker")
	}
}

func TestPrivateTmp(t *testing.T) {
	for kind, want := range map[filesystemKind]string{
		kindDisk: "/tmp/spore/sandbox_a-b_c", kindRAM: "/state/sandbox_a-b_c", kindUnknown: "/state/sandbox_a-b_c",
	} {
		path, notice, err := placePrivateTmp("/tmp", "/state", "a-b_c", func(string) filesystemKind { return kind })
		if err != nil || path != want || (notice == "") != (kind == kindDisk) {
			t.Error(kind, path, notice, err)
		}
	}
	for _, id := range []string{"", "..", "a/b", strings.Repeat("a", 65)} {
		if ValidSessionID(id) {
			t.Error("accepted", id)
		}
	}
	base := t.TempDir()
	path := base + "/spore/sandbox_x"
	if err := ensurePrivateTmp(path); err != nil {
		t.Fatal(err)
	}
	if info, _ := os.Stat(path); info.Mode().Perm() != 0o700 || ScratchOwnerState(path) != OwnerLive {
		t.Error("not private or not claimed")
	}
	testutil.Check(t, os.Chmod(path, 0o755))
	if err := ensurePrivateTmp(path); err == nil || !strings.Contains(err.Error(), "open to other users") {
		t.Error(err)
	}
	elsewhere := t.TempDir()
	testutil.Check(t, os.RemoveAll(path))
	testutil.Check(t, os.Symlink(elsewhere, path))
	if err := ensurePrivateTmp(path); err == nil || !strings.Contains(err.Error(), "symbolic link") {
		t.Error(err)
	}
	if entries, _ := os.ReadDir(elsewhere); len(entries) != 0 {
		t.Error("wrote through a link")
	}
	if err := ensurePrivateTmp(base + "/absent/spore/x"); err == nil || !strings.Contains(err.Error(), "not usable") {
		t.Error(err)
	}
}

func TestQuota(t *testing.T) {
	processes, memory := uint32(2), uint64(32*mib)
	request := QuotaRequest{MaxProcesses: &processes, MemoryBytes: &memory}
	all := QuotaCapabilities{true, true, true, true}
	report, err := NewQuotaReport(request, "bubblewrap", all)
	if err != nil || *report.AggregateMemoryBytes != 64*mib {
		t.Error(report, err)
	}
	if _, err := NewQuotaReport(request, "none", QuotaCapabilities{}); err == nil || !strings.Contains(err.Error(), "max_processes, memory_bytes") {
		t.Error(err)
	}
	zero := uint32(0)
	if (QuotaRequest{MaxProcesses: &zero}).Validate() == nil {
		t.Error("zero processes")
	}
	var ledger quotaLedger
	one := uint32(1)
	release, err := ledger.acquire(&one)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := ledger.acquire(&one); err == nil {
		t.Error("over quota")
	}
	release()
	if _, err := ledger.acquire(&one); err != nil {
		t.Error(err)
	}
}

func TestKnownHostsAndSocket(t *testing.T) {
	root := t.TempDir()
	home, workspace := root+"/home", root+"/work"
	testutil.Check(t, os.MkdirAll(home+"/.ssh", 0o700))
	testutil.Check(t, os.Mkdir(workspace, 0o700))
	listener, err := net.Listen("unix", root+"/agent.sock")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, listener)
	profile := &Profile{SSHAgent: root + "/agent.sock", DenyHome: home, Workspace: workspace}
	if _, found, err := knownHosts(profile); found || err != nil {
		t.Error("absent file", err)
	}
	file := home + "/.ssh/known_hosts"
	write(t, file, "# c\n\ngithub.com ssh-ed25519 YWJjZA==\n@cert-authority *.example.org ssh-rsa YWJjZA== note\r\nh sk-ssh-ed25519-cert-v01@openssh.com YWJjZA==\n", 0o600)
	public, found, err := knownHosts(profile)
	want := "github.com ssh-ed25519 YWJjZA==\n@cert-authority *.example.org ssh-rsa YWJjZA==\nh sk-ssh-ed25519-cert-v01@openssh.com YWJjZA==\n"
	if !found || err != nil || string(public) != want {
		t.Errorf("%q %v", public, err)
	}
	for _, content := range []string{
		"-----BEGIN OPENSSH PRIVATE KEY-----\n", "host ssh-ed25519\n", "host unknown YWJj\n",
		"@unknown host ssh-ed25519 YWJj\n", "host ssh-ed25519 bad!\n", "host ssh-ed25519 YWJj\x00\n",
		"host ssh-ed25519 \xff\n", strings.Repeat(" ", mib+1),
	} {
		write(t, file, content, 0o600)
		if _, _, err := knownHosts(profile); err == nil {
			t.Errorf("accepted %.40q", content)
		}
	}
	write(t, file, "h ssh-ed25519 YWJj\n", 0o666)
	if _, _, err := knownHosts(profile); err == nil {
		t.Error("writable file")
	}
	testutil.Check(t, os.Remove(file))
	write(t, root+"/public", "h ssh-ed25519 YWJj\n", 0o600)
	testutil.Check(t, os.Symlink(root+"/public", file))
	if _, _, err := knownHosts(profile); err == nil {
		t.Error("link")
	}

	if source, err := sshSocket(profile); err != nil || filepath.Base(source) != "agent.sock" {
		t.Error(source, err)
	}
	profile.WritableRoots = []string{root}
	if _, err := sshSocket(profile); err == nil {
		t.Error("socket inside a shared root")
	}
	profile.WritableRoots = nil
	for _, source := range []string{"relative", root + "/absent", root + "/public"} {
		profile.SSHAgent = source
		if _, err := sshSocket(profile); err == nil {
			t.Error("accepted", source)
		}
	}
}

func TestContainer(t *testing.T) {
	root := t.TempDir()
	log := root + "/log"
	engine := root + "/engine"
	write(t, engine, "#!/bin/sh\necho \"$@\" >> "+log+"\nexit 1\n", 0o700)
	runtime, err := newContainerRuntime("docker", "absent:latest")
	if err != nil {
		t.Fatal(err)
	}
	runtime.program = engine
	ctx := context.Background()
	if _, err := runtime.pinImage(ctx, ctx); err == nil || !strings.Contains(err.Error(), "no pull") {
		t.Error(err)
	}
	calls, _ := os.ReadFile(log)
	if string(calls) != "--host unix:///var/run/docker.sock image inspect --format {{.Id}} absent:latest\n" {
		t.Errorf("%q", calls)
	}
	for _, image := range []string{"", "-x", "a b", "a,b"} {
		if _, err := newContainerRuntime("docker", image); err == nil {
			t.Error("accepted", image)
		}
	}
	workspace := t.TempDir()
	folder(t, workspace+"/s")
	write(t, workspace+"/f", "x", 0o600)
	profile := &Profile{Workspace: workspace, ReadOnlyRoots: []string{"/r"}}
	arguments, err := runtime.arguments(profile, containerRun{empty: "/e", masks: []deniedMask{{"/workspace/s", true}, {"/workspace/f", false}}}, "n", "sha256:x")
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{
		"--network=none", "--cap-drop=ALL", "--read-only", "--cpus", "1.000",
		"type=bind,src=/r,dst=/references/0,readonly", "type=bind,src=/e,dst=/workspace/s,readonly",
		"type=bind,src=/dev/null,dst=/workspace/f,readonly",
	} {
		if !slices.Contains(arguments, want) {
			t.Error("missing", want)
		}
	}
	profile.Workspace = "/w,dst=/"
	if _, err := runtime.arguments(profile, containerRun{}, "n", "i"); err == nil {
		t.Error("a comma changes the mount")
	}
}
