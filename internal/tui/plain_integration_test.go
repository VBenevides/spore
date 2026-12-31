package tui

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

// The same test runs against either the Rust or Go server binary, without
// linking any harness, tool, or credential implementation into the client.
func TestPlainWithServerBinary(t *testing.T) {
	server := os.Getenv("SPORE_TEST_SERVER")
	if server == "" {
		t.Skip("set SPORE_TEST_SERVER to a local server binary")
	}
	root := t.TempDir()
	workspace := filepath.Join(root, "work")
	state := filepath.Join(root, "state")
	for _, path := range []string{workspace, state} {
		if e := os.Mkdir(path, 0o700); e != nil {
			t.Fatal(e)
		}
	}
	if e := os.WriteFile(filepath.Join(workspace, "hello.txt"), []byte("hello fixture\n"), 0o600); e != nil {
		t.Fatal(e)
	}
	reply := func(text string, tools []any) map[string]any {
		if tools == nil {
			tools = []any{}
		}
		return map[string]any{"text": text, "tool_calls": tools, "usage": map[string]uint64{"input_tokens": 0, "output_tokens": 0}, "stop_reason": "stop"}
	}
	steps := []any{map[string]any{"reply": reply("", []any{map[string]any{"id": "r1", "name": "read", "arguments": map[string]any{"path": "hello.txt"}}})}, map[string]any{"reply": reply("done reading", nil)}}
	b, e := json.Marshal(steps)
	if e != nil {
		t.Fatal(e)
	}
	script := filepath.Join(root, "script.json")
	if e = os.WriteFile(script, b, 0o600); e != nil {
		t.Fatal(e)
	}
	c, events, e := SpawnConnection(server, []string{"--backend", "none", "--no-delegate", "--no-auto-resume", "--workspace", workspace, "--state-dir", state, "--script", script})
	if e != nil {
		t.Fatal(e)
	}
	defer testutil.Close(t, c)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	var out, diagnostics bytes.Buffer
	e = RunPlain(ctx, c, events, strings.NewReader("read hello.txt"), &out, &diagnostics)
	if e != nil || out.String() != "done reading\n" {
		t.Fatal(e, out.String(), diagnostics.String())
	}
	if e = c.Close(); e != nil {
		t.Fatal(e)
	}
}
