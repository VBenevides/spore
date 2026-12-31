package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func lspFixture(t *testing.T, advanced bool) (string, Profile) {
	t.Helper()
	root, err := os.MkdirTemp("", "lsp-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, os.RemoveAll(root)) })
	workspace := root + "/w"
	for _, directory := range []string{workspace, root + "/s", root + "/h/.ssh"} {
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("HOME", root+"/h")
	profile := Profile{Workspace: workspace, Scratch: root + "/s"}
	fixtureName := filepath.Join("..", "..", "tests", "fixtures", "lsp_server.py")
	if advanced {
		fixtureName = filepath.Join("..", "..", "tests", "fixtures", "lsp_advanced.py")
	}
	data, err := os.ReadFile(fixtureName)
	if err != nil {
		t.Fatal(err)
	}
	write(t, workspace+"/fixture.py", string(data), 0o600)
	if advanced {
		write(t, workspace+"/source.rs", "fn main() {}\n", 0o600)
		write(t, workspace+"/nested.rs", "fn nested() {}\n", 0o600)
	} else {
		write(t, workspace+"/source.rs", "fn café() {}\n", 0o600)
	}
	return workspace, profile
}

func lspRequest(action, mode, query, newName string) Operation {
	return Operation{Kind: OpLSP, Path: "source.rs", Program: "/usr/bin/python3",
		Arguments: []string{"fixture.py", mode}, Language: "rust", Action: action,
		Query: query, NewName: newName}
}

func lspJSON(t *testing.T, text string) map[string]any {
	t.Helper()
	var value map[string]any
	if err := json.Unmarshal([]byte(text), &value); err != nil {
		t.Fatalf("decode %q: %v", text, err)
	}
	return value
}

func TestLSPAllActionsSyncDiskAndClose(t *testing.T) {
	workspace, profile := lspFixture(t, false)
	environment := create(t, "none", profile)
	for _, action := range []string{"definition", "references", "hover", "document_symbols", "diagnostics"} {
		output, err := exec1(environment, lspRequest(action, "normal", "", ""))
		if err != nil {
			t.Fatal(action, err)
		}
		result := lspJSON(t, output.Stdout)
		if result["position_encoding"] != "utf-16" {
			t.Fatal(action, result)
		}
		switch action {
		case "definition", "references":
			locations := result["result"].([]any)
			if !strings.HasPrefix(locations[0].(map[string]any)["uri"].(string), "file://") {
				t.Fatal(action, result)
			}
		case "hover":
			contents := result["result"].(map[string]any)["contents"].(map[string]any)
			if contents["value"] != "fn café() {}\n" {
				t.Fatal(contents)
			}
		case "document_symbols":
			if result["result"].([]any)[0].(map[string]any)["name"] != "symbol" {
				t.Fatal(result)
			}
		case "diagnostics":
			if _, ok := result["result"].(map[string]any)["items"].([]any); !ok {
				t.Fatal(result)
			}
		}
	}
	write(t, workspace+"/source.rs", "// changed\n", 0o600)
	output, err := exec1(environment, lspRequest("hover", "normal", "", ""))
	if err != nil || !strings.Contains(output.Stdout, "changed") {
		t.Fatal(output, err)
	}
	output, err = exec1(environment, lspRequest("diagnostics", "push", "", ""))
	if err != nil {
		t.Fatal(err)
	}
	if items := lspJSON(t, output.Stdout)["result"].([]any); len(items) != 0 {
		t.Fatal(items)
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestLSPMalformedCrashTimeoutAndCancellation(t *testing.T) {
	_, profile := lspFixture(t, false)
	environment := create(t, "none", profile)
	for _, mode := range []string{"malformed", "oversized", "crash", "timeout"} {
		if _, err := exec1(environment, lspRequest("hover", mode, "", "")); err == nil {
			t.Fatal(mode)
		}
	}
	_, err := exec1(environment, lspRequest("hover", "crash", "", ""))
	if err == nil || !strings.Contains(err.Error(), "fixture startup failed") {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(50*time.Millisecond, cancel)
	_, err = environment.Execute(ctx, lspRequest("hover", "timeout", "", ""))
	cancel()
	if !errors.Is(err, ErrCancelled) {
		t.Fatalf("cancelled timeout: %v", err)
	}
}

func TestLSPServerCountAndPositionBounds(t *testing.T) {
	workspace, profile := lspFixture(t, false)
	environment := create(t, "none", profile)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		_, err := environment.Execute(ctx, lspRequest("hover", "timeout", "", ""))
		done <- err
	}()
	time.Sleep(150 * time.Millisecond)
	_, err := exec1(environment, lspRequest("hover", "normal", "", ""))
	if err == nil || !strings.Contains(err.Error(), "busy") {
		t.Fatal(err)
	}
	cancel()
	if err := <-done; err == nil {
		t.Fatal("cancelled request succeeded")
	}
	write(t, workspace+"/source.rs", "😀\n", 0o600)
	request := lspRequest("hover", "normal", "", "")
	request.Character = 1
	if _, err := exec1(environment, request); err == nil {
		t.Fatal("accepted a position inside a surrogate pair")
	}
	request.Character = 2
	if _, err := exec1(environment, request); err != nil {
		t.Fatal(err)
	}
}

func TestLSPAdvancedActionsAndBounds(t *testing.T) {
	workspace, profile := lspFixture(t, true)
	environment := create(t, "none", profile)
	cases := []struct {
		action, method, query, newName string
	}{
		{"implementation", "textDocument/implementation", "", ""},
		{"type_definition", "textDocument/typeDefinition", "", ""},
		{"signature_help", "textDocument/signatureHelp", "", ""},
		{"document_symbols", "textDocument/documentSymbol", "", ""},
		{"workspace_symbols", "workspace/symbol", "main", ""},
		{"formatting", "textDocument/formatting", "", ""},
		{"rename", "textDocument/rename", "", "renamed"},
	}
	for _, c := range cases {
		output, err := exec1(environment, lspRequest(c.action, "normal", c.query, c.newName))
		if err != nil {
			t.Fatal(c.action, err)
		}
		value := lspJSON(t, output.Stdout)
		if value["position_encoding"] != "utf-16" {
			t.Fatal(c.action, value)
		}
		switch c.action {
		case "implementation", "type_definition":
			if len(value["result"].([]any)) != 1 {
				t.Fatal(c.action, value)
			}
		case "signature_help":
			if strings.Contains(output.Stdout, "\\u001b") || strings.Contains(output.Stdout, "\\u0007") {
				t.Fatal(output.Stdout)
			}
			signature := value["result"].(map[string]any)["signatures"].([]any)[0].(map[string]any)
			if !strings.Contains(signature["documentation"].(map[string]any)["value"].(string), "control") {
				t.Fatal(signature)
			}
		case "document_symbols":
			symbol := value["result"].([]any)[0].(map[string]any)
			if symbol["name"] != "symbol0" || symbol["children"].([]any)[0].(map[string]any)["name"] != "nested" {
				t.Fatal(symbol)
			}
		case "workspace_symbols":
			if value["action"] != "workspace_symbols" || value["query"] != "main" || len(value["result"].([]any)) != 2 || value["truncated"] != nil {
				t.Fatal(value)
			}
		case "formatting":
			if len(value["result"].([]any)) != 2 || value["result"].([]any)[0].(map[string]any)["newText"] != "formatted\n" {
				t.Fatal(value)
			}
			if data, _ := os.ReadFile(workspace + "/source.rs"); string(data) != "fn main() {}\n" {
				t.Fatal(string(data))
			}
		case "rename":
			preview := value["result"].(map[string]any)
			if preview["preview"] != true || preview["file_count"] != float64(2) || preview["edit_count"] != float64(2) {
				t.Fatal(preview)
			}
			if _, ok := preview["changes"].(map[string]any)["source.rs"]; !ok || strings.Contains(output.Stdout, workspace) {
				t.Fatal(output.Stdout)
			}
			if data, _ := os.ReadFile(workspace + "/source.rs"); string(data) != "fn main() {}\n" {
				t.Fatal(string(data))
			}
		}
	}
	methods, _ := os.ReadFile(workspace + "/lsp-requests.log")
	want := make([]string, len(cases))
	for i, c := range cases {
		want[i] = c.method
	}
	if strings.Join(strings.Split(strings.TrimSpace(string(methods)), "\n"), ",") != strings.Join(want, ",") {
		t.Fatal(string(methods))
	}
	// Workspace symbols truncate at 200 and stay under the output bound.
	output, err := exec1(environment, lspRequest("workspace_symbols", "normal", "many", ""))
	if err != nil {
		t.Fatal(err)
	}
	value := lspJSON(t, output.Stdout)
	if len(value["result"].([]any)) != 200 || value["truncated"] != true || len(output.Stdout) >= 48_000 {
		t.Fatal(len(output.Stdout), value["truncated"])
	}
	for _, query := range []string{"", " padded", "line\nbreak", "bell\u0007", strings.Repeat("x", 257)} {
		if _, err := exec1(environment, lspRequest("workspace_symbols", "normal", query, "")); err == nil {
			t.Fatal("query", query)
		}
	}
	if _, err := exec1(environment, lspRequest("workspace_symbols", "normal", "main", "unused")); err == nil {
		t.Fatal("accepted new_name on workspace_symbols")
	}
	write(t, workspace+"/source.rs", "// MANY_FORMAT\n", 0o600)
	if _, err := exec1(environment, lspRequest("formatting", "normal", "", "")); err == nil {
		t.Fatal("oversized formatting accepted")
	}
	write(t, workspace+"/source.rs", "// MANY_SYMBOLS\n", 0o600)
	if _, err := exec1(environment, lspRequest("document_symbols", "normal", "", "")); err == nil {
		t.Fatal("oversized document symbols accepted")
	}
	for _, name := range []string{"", " padded", "line\nbreak", "bell\u0007", strings.Repeat("x", 257)} {
		if _, err := exec1(environment, lspRequest("rename", "normal", "", name)); err == nil {
			t.Fatalf("new name %q", name)
		}
	}
	// A malformed rename preview fails without applying edits.
	write(t, workspace+"/source.rs", "fn main() {}\n", 0o600)
	for _, name := range []string{"traversal", "absolute", "many_files", "many_edits", "both", "bad_shape", "resource"} {
		if _, err := exec1(environment, lspRequest("rename", "normal", "", name)); err == nil {
			t.Fatal("rename", name)
		}
	}
	write(t, workspace+"/nested.rs", "fn nested() {}\n", 0o600)
	if output, err := exec1(environment, lspRequest("rename", "normal", "", "doc_changes")); err != nil ||
		lspJSON(t, output.Stdout)["result"].(map[string]any)["changes"].(map[string]any)["nested.rs"] == nil {
		t.Fatal(output, err)
	}
	output, err = exec1(environment, lspRequest("rename", "normal", "", "empty"))
	if err != nil {
		t.Fatal(err)
	}
	empty := lspJSON(t, output.Stdout)["result"].(map[string]any)
	if empty["file_count"] != float64(0) || empty["edit_count"] != float64(0) {
		t.Fatal(empty)
	}
}

func TestLSPRenameRejectsSymlinkAndCancellationReleasesSlot(t *testing.T) {
	workspace, profile := lspFixture(t, true)
	outside := t.TempDir()
	write(t, outside+"/outside.rs", "secret\n", 0o600)
	testutil.Check(t, os.Symlink(outside+"/outside.rs", workspace+"/link.rs"))
	environment := create(t, "none", profile)
	if _, err := exec1(environment, lspRequest("rename", "normal", "", "symlink")); err == nil {
		t.Fatal("symlink rename accepted")
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		_, err := environment.Execute(ctx, lspRequest("rename", "request_timeout", "", "renamed"))
		done <- err
	}()
	log := workspace + "/lsp-requests.log"
	for deadline := time.Now().Add(10 * time.Second); time.Now().Before(deadline); {
		if data, _ := os.ReadFile(log); strings.Contains(string(data), "textDocument/rename") {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	cancel()
	if err := <-done; !errors.Is(err, ErrCancelled) {
		t.Fatal(err)
	}
	output, err := exec1(environment, lspRequest("rename", "normal", "", "renamed"))
	if err != nil || lspJSON(t, output.Stdout)["result"].(map[string]any)["preview"] != true {
		t.Fatal(output, err)
	}
}

func TestLSPStderrBoundsAndRecovery(t *testing.T) {
	_, profile := lspFixture(t, true)
	environment := create(t, "none", profile)
	hover := func(mode string) (Output, error) {
		return exec1(environment, lspRequest("hover", mode, "", ""))
	}
	if output, err := hover("chatty:16384"); err != nil || len(output.Stderr) != 16_384 {
		t.Fatal(len(output.Stderr), err)
	}
	if output, err := hover("chatty:16385"); err != nil || len(output.Stderr) > 16_385 || len(output.Stderr) < 16_384 {
		t.Fatal(len(output.Stderr), err)
	}
	if output, err := hover("chatty:10485760"); err != nil || len(output.Stderr) > 16_385 {
		t.Fatal(len(output.Stderr), err)
	}
	if output, err := hover("chatty_shutdown"); err != nil || len(output.Stderr) > 16_385 {
		t.Fatal(len(output.Stderr), err)
	}
	if output, err := hover("bad_utf8"); err != nil || !strings.Contains(output.Stderr, "\uFFFD") {
		t.Fatal(output, err)
	}
	if output, err := hover("normal"); err != nil || output.Stderr != "" {
		t.Fatal(output, err)
	}
	if _, err := hover("crash_logged"); err == nil || !strings.Contains(err.Error(), "fixture final words") {
		t.Fatal(err)
	}
	// The server stays reusable until shutdown; a descendant holding stderr
	// does not fail a successful request or hang cleanup.
	if output, err := hover("stderr_holder"); err != nil {
		t.Fatal(output, err)
	}
	// Chatty endless logs cancel promptly and leave the environment usable.
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(200*time.Millisecond, cancel)
	started := time.Now()
	_, err := environment.Execute(ctx, lspRequest("hover", "chatty_forever", "", ""))
	cancel()
	if !errors.Is(err, ErrCancelled) || time.Since(started) > 3*time.Second {
		t.Fatal(err, time.Since(started))
	}
	if _, err := exec1(environment, lspRequest("hover", "normal", "", "")); err != nil {
		t.Fatal(err)
	}
	started = time.Now()
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if time.Since(started) > 3*time.Second {
		t.Fatal("shutdown waited on a descendant holding stderr")
	}
}

func TestLSPReuseRestartAndShutdown(t *testing.T) {
	workspace, profile := lspFixture(t, false)
	environment := create(t, "none", profile)
	for index := 0; index < 10; index++ {
		text := "fn value_" + strconv.Itoa(index) + "() -> i32 { " + strconv.Itoa(index) + " }\n"
		write(t, workspace+"/source.rs", text, 0o600)
		output, err := exec1(environment, lspRequest("hover", "starts", "", ""))
		if err != nil || lspJSON(t, output.Stdout)["result"].(map[string]any)["contents"].(map[string]any)["value"] != text {
			t.Fatal(output, err)
		}
	}
	starts, _ := os.ReadFile(workspace + "/lsp-starts.log")
	if lines := strings.Count(strings.TrimSpace(string(starts)), "\n") + 1; string(starts) == "" || lines != 1 {
		t.Fatal(string(starts))
	}
	write(t, workspace+"/source.rs", "// external edit\n", 0o600)
	output, err := exec1(environment, lspRequest("hover", "starts", "", ""))
	if err != nil || lspJSON(t, output.Stdout)["result"].(map[string]any)["contents"].(map[string]any)["value"] != "// external edit\n" {
		t.Fatal(output, err)
	}
	if _, err := exec1(environment, lspRequest("hover", "crash_once", "", "")); err == nil || !strings.Contains(err.Error(), "fixture crash once") {
		t.Fatal(err)
	}
	output, err = exec1(environment, lspRequest("hover", "crash_once", "", ""))
	if err != nil || !strings.Contains(output.Stderr, "restarted") ||
		lspJSON(t, output.Stdout)["result"].(map[string]any)["contents"].(map[string]any)["value"] != "// external edit\n" {
		t.Fatal(output, err)
	}
	starts, _ = os.ReadFile(workspace + "/lsp-starts.log")
	if lines := strings.Count(strings.TrimSpace(string(starts)), "\n") + 1; lines != 3 {
		t.Fatal(string(starts))
	}
	if _, err := exec1(environment, lspRequest("hover", "pid", "", "")); err != nil {
		t.Fatal(err)
	}
	pidData, err := os.ReadFile(workspace + "/lsp-pid.log")
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(pidData)))
	if err != nil {
		t.Fatal(err)
	}
	if err := environment.Shutdown(); err != nil {
		t.Fatal(err)
	}
	for start := time.Now(); syscall.Kill(pid, 0) == nil; {
		if status, _ := os.ReadFile("/proc/" + strconv.Itoa(pid) + "/stat"); strings.Contains(string(status), ") Z ") {
			break
		}
		if time.Since(start) > 2*time.Second {
			t.Fatal("language server survived shutdown")
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestLSPBubblewrapPathsAndIsolation(t *testing.T) {
	if _, err := systemProgram("bwrap"); err != nil {
		t.Skip(err)
	}
	_, profile := lspFixture(t, false)
	environment := create(t, "bubblewrap", profile)
	output, err := exec1(environment, lspRequest("hover", "normal", "", ""))
	if err != nil || !strings.Contains(output.Stdout, "fn café() {}") {
		t.Fatal(output, err)
	}
	request := lspRequest("hover", "normal", "", "")
	request.Path = "/etc/shadow"
	if _, err := exec1(environment, request); err == nil {
		t.Fatal("read outside workspace through LSP")
	}
}
