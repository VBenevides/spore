package harness

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func privateDir(t *testing.T) string {
	t.Helper()
	root := t.TempDir()
	if err := os.Chmod(root, 0o700); err != nil {
		t.Fatal(err)
	}
	return root
}

func subagentWorkspace(t *testing.T) string {
	t.Helper()
	root := privateDir(t)
	if err := os.MkdirAll(filepath.Join(root, "src"), 0o700); err != nil {
		t.Fatal(err)
	}
	for path, body := range map[string]string{
		"src/lib.go": "package a\n",
		"README.md":  "root\n",
		".env":       "secret\n",
		".netrc":     "secret\n",
		".npmrc":     "secret\n",
		".pgpass":    "secret\n",
	} {
		if err := os.WriteFile(filepath.Join(root, path), []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func TestSubagentCopyExcludesSecretsAndRecordsBase(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(child.id, "agent-") {
		t.Fatal(child.id)
	}
	for _, name := range []string{"src/lib.go", "README.md"} {
		if _, err := os.Stat(filepath.Join(child.root, name)); err != nil {
			t.Fatal(name, err)
		}
	}
	for _, name := range []string{".env", ".netrc", ".npmrc", ".pgpass"} {
		if _, err := os.Stat(filepath.Join(child.root, name)); err == nil {
			t.Fatal(name, "was copied")
		}
	}
	if len(child.base) != 2 {
		t.Fatal(child.base)
	}
	changes, err := child.changed()
	if err != nil || len(changes) != 0 {
		t.Fatal(changes, err)
	}
	info, err := os.Stat(child.root)
	if err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatal(info, err)
	}
	if err := child.discard(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(child.root); err == nil {
		t.Fatal("discard kept the copy")
	}
}

func TestSubagentGeneratedAndIgnoredContentStayOutOfCopies(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	if err := os.WriteFile(filepath.Join(parent, ".gitignore"), []byte("cache/\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"target", "node_modules", ".agent-work", "cache"} {
		directory := filepath.Join(parent, name)
		if err := os.Mkdir(directory, 0o700); err != nil {
			t.Fatal(err)
		}
		file, err := os.Create(filepath.Join(directory, "huge.bin"))
		if err != nil {
			t.Fatal(err)
		}
		if err := file.Truncate(maxCopyBytes + 1); err != nil {
			t.Fatal(err)
		}
		testutil.Close(t, file)
	}
	if err := os.WriteFile(filepath.Join(parent, "src", "untracked.go"), []byte("uncommitted input"), 0o600); err != nil {
		t.Fatal(err)
	}
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"target", "node_modules", ".agent-work", "cache"} {
		if _, err := os.Stat(filepath.Join(child.root, name)); err == nil {
			t.Fatal(name, "was copied")
		}
	}
	data, err := os.ReadFile(filepath.Join(child.root, "src", "untracked.go"))
	if err != nil || string(data) != "uncommitted input" {
		t.Fatal(string(data), err)
	}
	// Generated output in the copy never reaches inspection or apply.
	if err := os.Mkdir(filepath.Join(child.root, "target"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "target", "child-output"), []byte("build artifact"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "src", "new.go"), []byte("reviewed change"), 0o600); err != nil {
		t.Fatal(err)
	}
	changes, err := child.changed()
	if err != nil || len(changes) != 1 || changes[0].Path != "src/new.go" {
		t.Fatal(changes, err)
	}
	applied, err := child.apply(parent, nil)
	if err != nil || len(applied) != 1 {
		t.Fatal(applied, err)
	}
	if _, err := os.Stat(filepath.Join(parent, "target", "child-output")); err == nil {
		t.Fatal("generated output reached the parent")
	}
	if info, err := os.Stat(filepath.Join(parent, "target", "huge.bin")); err != nil || info.Size() != maxCopyBytes+1 {
		t.Fatal(info, err)
	}
}

func TestSubagentOrdinaryFilesEnforceCopyLimits(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	file, err := os.Create(filepath.Join(parent, "large-source.bin"))
	if err != nil {
		t.Fatal(err)
	}
	if err := file.Truncate(maxCopyBytes + 1); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, file)
	if _, err := prepareSubagent(state, parent); err == nil || !strings.Contains(err.Error(), "copy limits") {
		t.Fatalf("prepare: %v", err)
	}
	entries, err := os.ReadDir(filepath.Join(state, "agents"))
	if err != nil || len(entries) != 0 {
		t.Fatal("failed copy left a directory", entries, err)
	}
	// The file count limit also fails closed.
	state = privateDir(t)
	parent = subagentWorkspace(t)
	for index := 0; index <= maxCopyFiles; index++ {
		name := filepath.Join(parent, "file-"+strconv.Itoa(index))
		if err := os.WriteFile(name, []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := prepareSubagent(state, parent); err == nil || !strings.Contains(err.Error(), "copy limits") {
		t.Fatalf("file limit: %v", err)
	}
}

func TestSubagentChildEditsReachParentOnlyThroughApply(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "src", "lib.go"), []byte("package b\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "src", "new.go"), []byte("package c\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(filepath.Join(child.root, "README.md")); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(parent, "src", "lib.go"))
	if err != nil || string(data) != "package a\n" {
		t.Fatal("child edit reached the parent before apply")
	}
	changes, err := child.changed()
	if err != nil || len(changes) != 3 {
		t.Fatal(changes, err)
	}
	if changes[0].Path != "README.md" || changes[0].Kind != "deleted" || changes[0].Digest != nil ||
		changes[1].Path != "src/lib.go" || changes[1].Kind != "modified" ||
		changes[2].Path != "src/new.go" || changes[2].Kind != "added" {
		t.Fatalf("changes: %#v", changes)
	}
	applied, err := child.apply(parent, nil)
	if err != nil || len(applied) != 3 {
		t.Fatal(applied, err)
	}
	if data, err := os.ReadFile(filepath.Join(parent, "src", "lib.go")); err != nil || string(data) != "package b\n" {
		t.Fatal(string(data), err)
	}
	if _, err := os.Stat(filepath.Join(parent, "src", "new.go")); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(parent, "README.md")); err == nil {
		t.Fatal("deleted file remains")
	}
	if data, err := os.ReadFile(filepath.Join(parent, ".env")); err != nil || string(data) != "secret\n" {
		t.Fatal("secret seed changed")
	}
	recordData, err := os.ReadFile(filepath.Join(child.root, "result.json"))
	if err != nil {
		t.Fatal(err)
	}
	var provenance map[string]any
	if err := json.Unmarshal(recordData, &provenance); err != nil {
		t.Fatal(err)
	}
	if provenance["version"] != float64(1) {
		t.Fatal(provenance)
	}
	if list, ok := provenance["applied"].([]any); !ok || len(list) != 3 {
		t.Fatal(provenance)
	}
	if _, err := child.apply(parent, nil); err == nil {
		t.Fatal("repeat apply succeeded")
	}
}

func TestSubagentApplyRefusesConcurrentParentEditsAndMissingTargets(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "src", "lib.go"), []byte("child\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "src", "extra.go"), []byte("child\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(parent, "src", "lib.go"), []byte("parent edit\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err == nil || !strings.Contains(err.Error(), "changed after") {
		t.Fatalf("apply: %v", err)
	}
	if _, err := os.Stat(filepath.Join(parent, "src", "extra.go")); err == nil {
		t.Fatal("conflicting apply wrote another file")
	}
	if data, err := os.ReadFile(filepath.Join(parent, "src", "lib.go")); err != nil || string(data) != "parent edit\n" {
		t.Fatal(string(data), err)
	}

	state = privateDir(t)
	parent = subagentWorkspace(t)
	child, err = prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err == nil {
		t.Fatal("applied an empty change set")
	}
	if err := os.WriteFile(filepath.Join(child.root, "README.md"), []byte("child\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(filepath.Join(parent, "README.md")); err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err == nil {
		t.Fatal("applied over a removed parent file")
	}
	fresh, err := prepareSubagent(privateDir(t), parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(fresh.root, "src", "extra.go"), []byte("child\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(parent, "src", "extra.go"), []byte("parent\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := fresh.apply(parent, nil); err == nil {
		t.Fatal("applied over a new parent file")
	}
}

func TestSubagentStagingFailureLeavesParentUnchanged(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	if err := os.Mkdir(filepath.Join(parent, "sub"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(parent, "sub", "b.txt"), []byte("b\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "README.md"), []byte("child readme\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "sub", "b.txt"), []byte("child b\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(parent)
	if err != nil {
		t.Fatal(err)
	}
	locked := filepath.Join(parent, "sub")
	if err := os.Chmod(locked, 0o500); err != nil {
		t.Fatal(err)
	}
	_, applyErr := child.apply(parent, nil)
	if err := os.Chmod(locked, 0o700); err != nil {
		t.Fatal(err)
	}
	if applyErr == nil || !strings.Contains(strings.ToLower(applyErr.Error()), "permission denied") {
		t.Fatalf("apply: %v", applyErr)
	}
	if data, err := os.ReadFile(filepath.Join(parent, "README.md")); err != nil || string(data) != "root\n" {
		t.Fatal("staging failure changed README", string(data), err)
	}
	if data, err := os.ReadFile(filepath.Join(parent, "sub", "b.txt")); err != nil || string(data) != "b\n" {
		t.Fatal("staging failure changed sub/b.txt", string(data), err)
	}
	after, err := os.ReadDir(parent)
	if err != nil || len(after) != len(entries) {
		t.Fatal("staged temporary file was left behind", after, err)
	}
}

func TestSubagentChangeBoundsAndStaleCopies(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	for index := 0; index <= maxApplyFiles; index++ {
		name := filepath.Join(child.root, "src", "file-"+strconv.Itoa(index)+".go")
		if err := os.WriteFile(name, []byte("child\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := child.apply(parent, nil); err == nil || !strings.Contains(err.Error(), "more changes") {
		t.Fatalf("apply: %v", err)
	}
	root := child.root
	if err := child.discard(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(root); err == nil {
		t.Fatal("discard kept the copy")
	}
	stale, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.RemoveAll(stale.root); err != nil {
		t.Fatal(err)
	}
	if _, err := stale.changed(); err == nil {
		t.Fatal("removed copy reported a clean result")
	}
}

func TestSubagentSymlinksAreNeverCopiedOrFollowed(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	outside := privateDir(t)
	if err := os.WriteFile(filepath.Join(outside, "host.txt"), []byte("host\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(outside, "host.txt"), filepath.Join(child.root, "link")); err != nil {
		t.Fatal(err)
	}
	if _, err := child.changed(); err == nil {
		t.Fatal("accepted a symbolic link in the child copy")
	}
	if err := os.Symlink(filepath.Join(outside, "host.txt"), filepath.Join(parent, "parent-link")); err != nil {
		t.Fatal(err)
	}
	second, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(filepath.Join(second.root, "parent-link")); err == nil {
		t.Fatal("copied a parent symlink")
	}
}

func TestSubagentApplyRefusesProtectedParentPaths(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	outside := privateDir(t)
	if err := os.Mkdir(filepath.Join(outside, "dir"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(parent, "linked")); err != nil {
		t.Fatal(err)
	}
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	// The child creates a real directory with the name of the parent symlink and
	// a protected file that was never part of the base.
	if err := os.Mkdir(filepath.Join(child.root, "linked"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "linked", "escape.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err == nil {
		t.Fatal("apply followed a parent symlink directory")
	}
	if _, err := os.Stat(filepath.Join(outside, "dir", "escape.txt")); err == nil {
		t.Fatal("apply escaped the parent workspace")
	}
	if err := os.RemoveAll(filepath.Join(child.root, "linked")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, ".env"), []byte("new"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err == nil || !strings.Contains(err.Error(), "protected path") {
		t.Fatalf("apply over secret name: %v", err)
	}
	if data, err := os.ReadFile(filepath.Join(parent, ".env")); err != nil || string(data) != "secret\n" {
		t.Fatal("secret file changed")
	}
}

func TestSubagentApplyKeepsExecutableMode(t *testing.T) {
	state := privateDir(t)
	parent := subagentWorkspace(t)
	script := filepath.Join(parent, "run.sh")
	if err := os.WriteFile(script, []byte("old\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	child, err := prepareSubagent(state, parent)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child.root, "run.sh"), []byte("new\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	if _, err := child.apply(parent, nil); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(script)
	if err != nil || info.Mode().Perm() != 0o700 {
		t.Fatalf("mode was not kept: %v %v", info.Mode(), err)
	}
}

func TestSubagentSweepRetention(t *testing.T) {
	const old = "agent-00000000000000aa"
	const live = "agent-00000000000000bb"
	seed := func(state, name string) string {
		root := filepath.Join(state, "agents", name)
		if err := os.MkdirAll(filepath.Join(root, "src"), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(root, "src", "lib.go"), []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
		return root
	}
	state := privateDir(t)
	root := seed(state, old)
	now := time.Now()
	before := now.Add(agentRetention - time.Minute)
	if removed := sweepAgents(state, map[string]bool{}, before); len(removed) != 0 {
		t.Fatal(removed)
	}
	if _, err := os.Stat(root); err != nil {
		t.Fatal(err)
	}
	at := now.Add(agentRetention + time.Minute)
	if removed := sweepAgents(state, map[string]bool{}, at); len(removed) != 1 || removed[0] != old {
		t.Fatal(removed)
	}
	if _, err := os.Stat(root); err == nil {
		t.Fatal("expired copy was kept")
	}

	state = privateDir(t)
	liveRoot := seed(state, live)
	orphan := seed(state, old)
	late := time.Now().Add(agentRetention * 2)
	if removed := sweepAgents(state, map[string]bool{live: true}, late); len(removed) != 1 || removed[0] != old {
		t.Fatal(removed)
	}
	if _, err := os.Stat(liveRoot); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(orphan); err == nil {
		t.Fatal("orphan was kept")
	}

	state = privateDir(t)
	outside := privateDir(t)
	if err := os.WriteFile(filepath.Join(outside, "keep"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	agents := filepath.Join(state, "agents")
	if err := os.MkdirAll(filepath.Join(agents, "not-an-agent"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(agents, "agent-zz"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(agents, old)); err != nil {
		t.Fatal(err)
	}
	copyRoot := seed(state, live)
	if err := os.Symlink(outside, filepath.Join(copyRoot, "link")); err != nil {
		t.Fatal(err)
	}
	late = time.Now().Add(agentRetention * 2)
	if removed := sweepAgents(state, map[string]bool{}, late); len(removed) != 1 || removed[0] != live {
		t.Fatal(removed)
	}
	for _, path := range []string{filepath.Join(agents, "not-an-agent"), filepath.Join(agents, "agent-zz"), filepath.Join(outside, "keep"), filepath.Join(agents, old)} {
		if _, err := os.Lstat(path); err != nil {
			t.Fatal(path, err)
		}
	}
}

func TestSubagentSweepExpiredEvidence(t *testing.T) {
	state := privateDir(t)
	const old = "agent-00000000000000aa"
	directory := filepath.Join(state, "delegation", "session")
	if err := os.MkdirAll(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	eventPath := filepath.Join(directory, old+".json")
	journalPath := filepath.Join(directory, old+".jsonl")
	if err := os.WriteFile(eventPath, []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(journalPath, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	late := time.Now().Add(agentRetention * 2)
	removed := sweepAgents(state, map[string]bool{}, late)
	if len(removed) != 2 {
		t.Fatal(removed)
	}
	for _, path := range []string{eventPath, journalPath} {
		if _, err := os.Stat(path); err == nil {
			t.Fatal("expired evidence was kept", path)
		}
	}
}
