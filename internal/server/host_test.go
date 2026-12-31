package server

import (
	"context"
	"fmt"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

func TestServerExecAndUsage(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[]`)
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	if got := result(t, call(t, input, output, "1", protocol.ExecCommand{Command: "printf exec-output"})); got["exec_id"] != "exec-1" {
		t.Fatal(got)
	}
	for {
		frame := readTestFrame(t, output)
		params, _ := frame["params"].(map[string]any)
		if params["event"] == "tool_approval_requested" {
			t.Fatal("this command needs no approval")
		}
		if params["event"] == "exec_finished" {
			data := params["data"].(map[string]any)
			if data["id"] != "exec-1" || data["is_error"] != false {
				t.Fatal(data)
			}
			break
		}
	}
	if got := result(t, call(t, input, output, "2", protocol.UsageCommand{})); got["accounts"] == nil {
		t.Fatal(got)
	}
	// A scripted session never installs.
	if got := call(t, input, output, "3", protocol.InstallExtensionCommand{Name: "typst"}); got["error"] == nil {
		t.Fatal(got)
	}
}

func TestServerInstallsExtension(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	t.Setenv("PATH", t.TempDir())
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), "none"
	server, input, output, _ := serveTestApplication(t, config)
	// The request loop reads this only after the first request.
	server.host.install = func(context.Context, string, string) error { return nil }
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	got := result(t, call(t, input, output, "1", protocol.InstallExtensionCommand{Name: "typst"}))
	if got["message"] == nil || got["revision"] == nil {
		t.Fatal(got)
	}
}

func TestServerSendsInstallProgress(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	t.Setenv("PATH", t.TempDir())
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = t.TempDir(), filepath.Join(t.TempDir(), "state"), (&sandbox.DirectBackend{}).Name()
	server, input, output, _ := serveTestApplication(t, config)
	// The request loop reads this only after the first request.
	server.host.install = func(ctx context.Context, _, _ string) error {
		harness.ReportInstallProgress(ctx, harness.InstallProgress{Stage: "Downloading typst.tar.xz", Done: 1, Total: 2})
		return nil
	}
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "1", Command: protocol.InstallExtensionCommand{Name: "typst"}})
	var got map[string]any
	for {
		frame := readTestFrame(t, output)
		if frame["method"] == "install_progress" {
			got, _ = frame["params"].(map[string]any)
		}
		if frame["id"] == "1" {
			break
		}
	}
	// The step arrives before the reply that ends the installation.
	if got["name"] != "typst" || got["stage"] != "Downloading typst.tar.xz" || got["done"] != 1.0 || got["total"] != 2.0 {
		t.Fatal(got)
	}
}

func TestTurnRecordsUsage(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"ok","usage":{"input_tokens":7,"output_tokens":3}}}]`)
	state := server.app.Config().StateDir
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	call(t, input, output, "1", protocol.PromptCommand{Text: "hi"})
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
			break
		}
	}
	total := uint64(0)
	for _, usage := range harness.NewUsageHistory(state).Summaries(models.Now()) {
		total += usage.SevenDays.InputTokens
	}
	if total != 7 {
		t.Fatal(total)
	}
}

func TestServerExplainsMissingBrowserExtension(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(t.TempDir(), "state"), (&sandbox.DirectBackend{}).Name()
	config.Tools = []string{"read", "browser_use"}
	server, input, output, _ := serveTestApplication(t, config)
	// The request loop reads this only after the first request.
	server.host.install = func(context.Context, string, string) error { return nil }
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] != "notice" {
			continue
		}
		if data, _ := params["data"].(map[string]any); strings.Contains(fmt.Sprint(data["message"]), "> Extensions > Browser") {
			break
		}
	}
	got := result(t, call(t, input, output, "1", protocol.InstallExtensionCommand{Name: "browser"}))
	if !strings.Contains(fmt.Sprint(got["message"]), "restarts when idle") {
		t.Fatal(got)
	}
}
