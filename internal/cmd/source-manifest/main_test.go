package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func fixtureFile(t *testing.T, root, path string) {
	t.Helper()
	target := filepath.Join(root, path)
	if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(target, []byte("package fixture\n"), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestSourceInputsTrackProductionAddRenameAndDelete(t *testing.T) {
	root := t.TempDir()
	fixtureFile(t, root, "source_manifest.go")
	fixtureFile(t, root, "agent/first.go")
	before, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	fixtureFile(t, root, "agent/second.go")
	added, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Equal(before, added) || !bytes.Contains(added, []byte("agent/second.go")) {
		t.Fatal("new source omitted")
	}
	if err := os.Rename(filepath.Join(root, "agent/second.go"), filepath.Join(root, "agent/renamed.go")); err != nil {
		t.Fatal(err)
	}
	renamed, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(renamed, []byte("second.go")) || !bytes.Contains(renamed, []byte("renamed.go")) {
		t.Fatal("rename omitted")
	}
	if err := os.Remove(filepath.Join(root, "agent/renamed.go")); err != nil {
		t.Fatal(err)
	}
	removed, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(before, removed) {
		t.Fatal("deleted source retained")
	}
}

func TestSourceInputsExcludeTestsAndStayDeterministic(t *testing.T) {
	root := t.TempDir()
	fixtureFile(t, root, "source_manifest.go")
	fixtureFile(t, root, "agent/source.go")
	before, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	fixtureFile(t, root, "agent/new_test.go")
	fixtureFile(t, root, "harness/new_test.go")
	after, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(before, after) || bytes.Contains(after, []byte("_test.go")) {
		t.Fatal("tests entered production input set")
	}
	if err := os.WriteFile(filepath.Join(root, "agent/source.go"), []byte("changed contents"), 0o600); err != nil {
		t.Fatal(err)
	}
	changed, err := manifest(root)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(before, changed) {
		t.Fatal("content-only changes rewrote the path list")
	}
}

func TestSourceInputCheckDetectsStaleLists(t *testing.T) {
	root := t.TempDir()
	fixtureFile(t, root, "source_manifest.go")
	if err := run(root, true); err == nil {
		t.Fatal("missing list accepted")
	}
	if err := run(root, false); err != nil {
		t.Fatal(err)
	}
	if err := run(root, true); err != nil {
		t.Fatal(err)
	}
	fixtureFile(t, root, "models/new.go")
	if err := run(root, true); err == nil || !strings.Contains(err.Error(), "go generate") {
		t.Fatal("stale list accepted", err)
	}
	if err := run(root, false); err != nil {
		t.Fatal(err)
	}
	if err := run(root, true); err != nil {
		t.Fatal(err)
	}
}

func TestSourceInputsFailForMissingRoot(t *testing.T) {
	if _, err := manifest(filepath.Join(t.TempDir(), "missing")); err == nil {
		t.Fatal("missing source root accepted")
	}
}
