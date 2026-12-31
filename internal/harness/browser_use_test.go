package harness

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	computeruse "github.com/VBenevides/spore/extensions/compuser-use"
	"github.com/VBenevides/spore/internal/sandbox"
)

// The fixture adapter counts commands, so a reused process is visible.
func browserUseFixture(t *testing.T) (*BrowserUse, func(string) (string, error)) {
	t.Helper()
	root := t.TempDir()
	adapter := filepath.Join(root, "adapter.sh")
	must(t, os.WriteFile(adapter, []byte("#!/bin/sh\nn=0\nwhile read -r line; do n=$((n+1)); case $line in *stall*) sleep 30;; esac; echo \"{\\\"ok\\\":true,\\\"count\\\":$n}\"; done\n"), 0o755))
	tool, err := NewBrowserUse(&Config{Workspace: root})
	must(t, err)
	t.Cleanup(tool.Close)
	tool.launch = func() (sandbox.Operation, []string, error) { return sandbox.Operation{Program: adapter}, nil, nil }
	backend := &sandbox.DirectBackend{}
	environment, err := backend.Create(t.Context(), sandbox.Profile{Workspace: root, AllowUnsandboxed: true})
	must(t, err)
	t.Cleanup(func() { _ = environment.Shutdown() })
	return tool, func(arguments string) (string, error) {
		return tool.Execute(t.Context(), []byte(arguments), environment)
	}
}

const (
	browserStart = `{"action":"start"}`
	browserRead  = `{"action":"run","command":{"command":"read"}}`
)

func TestBrowserUseReusesFreshAndClose(t *testing.T) {
	_, call := browserUseFixture(t)
	run := func(arguments, want string) {
		t.Helper()
		output, err := call(arguments)
		if err != nil || !strings.Contains(output, want) {
			t.Fatalf("%s: %q %v", arguments, output, err)
		}
	}
	run(browserStart, "browser_id")
	run(browserRead, `"count":2`)
	run(browserStart, "browser_id")
	run(browserRead, `"count":3`)
	run(`{"action":"start","fresh":true}`, "browser_id")
	run(browserRead, `"count":2`)
	if _, err := call(`{"action":"run","command":{"command":"navigate","url":"file:///etc/hosts"}}`); err == nil {
		t.Fatal("a file URL was accepted")
	}
	run(browserRead, `"count":3`)
	run(`{"action":"close"}`, "closed")
	if _, err := call(browserRead); err == nil {
		t.Fatal("a command ran after close")
	}
}

func TestBrowserUseDeadlineFailsTheBrowser(t *testing.T) {
	tool, call := browserUseFixture(t)
	_, err := call(browserStart)
	must(t, err)
	if _, err := call(`{"action":"run","timeout_ms":200,"command":{"command":"type","selector":"a","text":"stall"}}`); err == nil || !strings.Contains(err.Error(), "deadline") {
		t.Fatal(err)
	}
	if status := tool.session.Status(); status.State != computeruse.Failed {
		t.Fatal(status)
	}
}
