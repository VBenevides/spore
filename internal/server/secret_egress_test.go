package server

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestShellOutputIsRedactedInEveryEncoding(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	app := server.app
	workspace := app.Config().Workspace
	const secret = "egress-private-value"
	encodings := []string{secret, "eulav-etavirp-sserge", "ZWdyZXNzLXByaXZhdGUtdmFsdWU=", "e g r e s s - p r i v a t e - v a l u e"}
	dotenv := filepath.Join(workspace, ".env")
	if err := os.WriteFile(dotenv, []byte("API_KEY="+secret+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	command := "printf '%s\\n' '" + strings.Join(encodings, "' '") + "'; printf '%s' '" + secret + "' >&2"
	// frames reads until done reports true, and no frame may hold the secret.
	frames := func(done func(map[string]any) bool) string {
		t.Helper()
		for {
			frame := readTestFrame(t, output)
			text := fmt.Sprint(frame)
			for _, encoded := range encodings {
				if strings.Contains(text, encoded) {
					t.Fatal("secret in protocol output", text)
				}
			}
			if frame["error"] != nil {
				t.Fatal(frame)
			}
			if done(frame) {
				return text
			}
		}
	}
	reply := func(id string, c protocol.Command) string {
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: c})
		return frames(func(f map[string]any) bool { return f["id"] == id })
	}
	reply("init", protocol.InitializeCommand{Version: 1})
	mode := "off"
	reply("policy", protocol.SetApprovalPolicyCommand{Mode: &mode})
	session := app.SessionID()
	jobs := server.app.Jobs()
	if _, err := jobs.Start(session, "secret-output", command, 5000, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := jobs.Wait(context.Background(), session, "secret-output", 5000); err != nil {
		t.Fatal(err)
	}
	if text := reply("output", protocol.JobOutputCommand{Session: session, ID: "secret-output"}); !strings.Contains(text, "[SECRET REDACTED]") {
		t.Fatal(text)
	}
	reply("exec", protocol.ExecCommand{Command: command})
	finished := frames(func(f map[string]any) bool {
		params, _ := f["params"].(map[string]any)
		return params["event"] == "exec_finished"
	})
	if !strings.Contains(finished, "[SECRET REDACTED]") {
		t.Fatal(finished)
	}
	if data, err := os.ReadFile(dotenv); string(data) != "API_KEY="+secret+"\n" {
		t.Fatal("the file changed", string(data), err)
	}
}

func TestFailedSecretScanKeepsOutputAndTheServer(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`)
	dotenv := filepath.Join(server.app.Config().Workspace, ".env")
	if err := os.WriteFile(dotenv, []byte("API_KEY='unclosed"), 0o600); err != nil {
		t.Fatal(err)
	}
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	mode := "off"
	result(t, call(t, input, output, "policy", protocol.SetApprovalPolicyCommand{Mode: &mode}))
	run := func(id string) string {
		result(t, call(t, input, output, id, protocol.ExecCommand{Command: "echo visible repaired-private-value"}))
		text, _ := nextEvent(t, output, "exec_finished")["output"].(string)
		return text
	}
	if text := run("broken"); !strings.Contains(text, "visible repaired-private-value") {
		t.Fatal(text)
	}
	if err := os.WriteFile(dotenv, []byte("API_KEY=repaired-private-value\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if text := run("repaired"); !strings.Contains(text, "visible") || !strings.Contains(text, "[SECRET REDACTED]") ||
		strings.Contains(text, "repaired-private-value") {
		t.Fatal(text)
	}
}
