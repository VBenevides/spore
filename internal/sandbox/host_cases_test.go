//go:build unix

package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func hostEnvironment(t *testing.T, profile Profile) Environment {
	t.Helper()
	environment, err := (&DirectBackend{}).Create(context.Background(), profile)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, environment.Shutdown()) })
	return environment
}

func checkFingerprints(t *testing.T, environment Environment, workspace string) {
	t.Helper()
	fingerprint := func(path string) (string, error) {
		output, err := exec1(environment, Operation{Kind: OpFingerprint, Path: path})
		return output.Stdout, err
	}
	put(t, filepath.Join(workspace, "input"), "one\x00binary")
	before, err := fingerprint("input")
	if err != nil || len(before) != 64 || strings.Contains(before, "binary") {
		t.Fatal(before, err)
	}
	requests := make([]ReadRequest, 64)
	for i := range requests {
		requests[i] = ReadRequest{Path: "input"}
	}
	output, err := exec1(environment, Operation{Kind: OpReadBatch, Requests: requests})
	var entries []ReadBatchEntry
	if err != nil || json.Unmarshal([]byte(output.Stdout), &entries) != nil || len(entries) != 64 || strings.Count(output.Stdout, before) != 64 {
		t.Fatal(output.Stdout, err)
	}
	put(t, filepath.Join(workspace, "input"), "two\x00binary")
	if after, err := fingerprint("input"); err != nil || after == before {
		t.Fatal(after, err)
	}
	put(t, filepath.Join(workspace, "large"), strings.Repeat("x", 1<<20+1))
	for _, path := range []string{"missing", ".", "/etc/shadow", "large"} {
		if _, err := fingerprint(path); err == nil {
			t.Error("fingerprint of", path)
		}
	}
}

func TestFingerprints(t *testing.T) {
	root := t.TempDir()
	checkFingerprints(t, hostEnvironment(t, Profile{Workspace: root}), root)
}

func TestSandboxFingerprints(t *testing.T) {
	root := t.TempDir()
	checkFingerprints(t, create(t, "bubblewrap", Profile{Workspace: root}), root)
}

func TestReadBatchTextAndErrors(t *testing.T) {
	root := t.TempDir()
	put(t, filepath.Join(root, "one"), "alpha\nbeta\n")
	put(t, filepath.Join(root, "two"), "gamma\n")
	put(t, filepath.Join(root, ".env"), "secret")
	environment := hostEnvironment(t, Profile{Workspace: root})
	batch := func(requests ...ReadRequest) []ReadBatchEntry {
		output, err := exec1(environment, Operation{Kind: OpReadBatch, Requests: requests})
		var entries []ReadBatchEntry
		if err != nil || output.ExitCode != 0 || json.Unmarshal([]byte(output.Stdout), &entries) != nil || len(entries) != len(requests) {
			t.Fatal(output.Stdout, err)
		}
		return entries
	}
	text := ReadRequest{Path: "one", Offset: new(2), Limit: new(5)}
	got := batch(ReadRequest{Path: "one"}, ReadRequest{Path: ".env"}, ReadRequest{Path: "two"}, text)
	if got[0].Error != "" || len(got[0].Hash) != 64 || !got[1].Denied || got[1].Error == "" || got[1].Hash != "" ||
		got[2].Error != "" || got[3].Error != "" || got[3].Start == nil || *got[3].Start != 2 || *got[3].End != 2 || got[3].Version != got[0].Hash {
		t.Fatal(got)
	}
	put(t, filepath.Join(root, "one"), "changed\n")
	text.Offset, text.Limit = new(1), new(1)
	if after := batch(text); after[0].Version == got[3].Version {
		t.Fatal("the version did not change")
	}
}

func TestShellEnvironmentNames(t *testing.T) {
	for _, key := range []string{"GOTMPDIR", "TMPDIR", "GOROOT", "CARGO_TARGET_DIR", "GOPATH", "GOMODCACHE", "GOCACHE"} {
		if err := ValidateShellEnvironment(map[string]string{key: "/tmp/value"}); err != nil {
			t.Error(key, err)
		}
	}
	for _, environment := range []map[string]string{
		{"OPENCODE_GO_API_KEY": "fake-secret"}, {"OPENAI_API_KEY": "fake-secret"}, {"OPENAI_COMPATIBLE_API_KEY": "fake-secret"},
		{"SPORE_ARBITRARY": "fake-secret"}, {"PATH": strings.Repeat("x", 4097)}, {"PATH": "bad\x00value"},
	} {
		if ValidateShellEnvironment(environment) == nil {
			t.Error("accepted", environment)
		}
	}
	root := t.TempDir()
	for _, key := range []string{"OPENAI_API_KEY", "OPENAI_COMPATIBLE_API_KEY", "ANTHROPIC_API_KEY", "LD_PRELOAD", "BASH_ENV", "HOME"} {
		profile := Profile{Workspace: root, Environment: map[string]string{key: "fake-secret"}}
		if _, err := (&DirectBackend{}).Create(context.Background(), profile); err == nil {
			t.Error("accepted", key)
		}
	}
	t.Setenv("OPENAI_API_KEY", "host-secret")
	t.Setenv("SSH_AUTH_SOCK", "/tmp/host-agent")
	output, err := exec1(hostEnvironment(t, Profile{Workspace: root}),
		shellOp(`test -z "$OPENAI_API_KEY$ANTHROPIC_API_KEY$SSH_AUTH_SOCK" && printf clean`))
	if err != nil || output.Stdout != "clean" {
		t.Fatal(output, err)
	}
}

func TestShellTildeIsTheUserHome(t *testing.T) {
	root := t.TempDir()
	private, user := filepath.Join(root, "private-home"), os.Getenv("HOME")
	for _, inherit := range []bool{false, true} {
		environment := hostEnvironment(t, Profile{Workspace: root, Home: private, InheritEnvironment: inherit})
		for _, kind := range []OperationKind{OpShell, OpManagedShell} {
			output, err := exec1(environment, Operation{Kind: kind, Command: `printf '%s\n' ~ ~/repo "$HOME" '~'`, TimeoutMS: 5000})
			if want := user + "\n" + user + "/repo\n" + private + "\n~\n"; err != nil || output.ExitCode != 0 || output.Stdout != want {
				t.Error(inherit, kind, output, err)
			}
		}
	}
}

func TestFakeRecordsARefusedOperation(t *testing.T) {
	fake := &FakeEnvironment{}
	if _, err := exec1(fake, shellOp("not a real executable")); err == nil || len(fake.Operations()) != 1 {
		t.Fatal(err, fake.Operations())
	}
}

func TestDirectBackendIsExplicit(t *testing.T) {
	root := t.TempDir()
	put(t, filepath.Join(root, "hello"), "hello\nworld\n")
	if _, err := SelectBackend("docker"); err == nil {
		t.Error("docker needs a configuration")
	}
	backend, err := SelectBackend("none")
	if err != nil {
		t.Fatal(err)
	}
	environment, err := backend.Create(context.Background(), Profile{Workspace: root})
	if err != nil {
		t.Fatal(err)
	}
	if isolation := environment.Isolation(); isolation.Filesystem || isolation.Backend != "none" {
		t.Error(isolation)
	}
	read := Operation{Kind: OpRead, Path: "hello", Offset: 2, Limit: 1}
	output, err := exec1(environment, read)
	if want := "Version: " + digest([]byte("hello\nworld\n")) + "\nRead-Range: 2-2\n2: world\n"; err != nil || output.Stdout != want {
		t.Fatal(output.Stdout, err)
	}
	testutil.Check(t, environment.Shutdown())
	if _, err := exec1(environment, read); !errors.Is(err, ErrDenied) {
		t.Fatal(err)
	}
}

func TestFileToolsRejectEscapeAndReadOnlyRoots(t *testing.T) {
	root, references := t.TempDir(), t.TempDir()
	reference := filepath.Join(references, "reference")
	put(t, reference, "unchanged")
	environment := hostEnvironment(t, Profile{Workspace: root, ReadOnlyRoots: []string{references}})
	if _, err := exec1(environment, Operation{Kind: OpWrite, Path: reference, Content: "bad"}); err == nil {
		t.Error("wrote a read-only root")
	}
	if _, err := exec1(environment, Operation{Kind: OpRead, Path: "../escape", Offset: 1, Limit: 1}); err == nil {
		t.Error("read outside the workspace")
	}
	if data, _ := os.ReadFile(reference); string(data) != "unchanged" {
		t.Error(string(data))
	}
}
