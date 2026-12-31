package server

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func startTestServer(t *testing.T, script string, adjust ...func(*harness.Config)) (*Server, io.WriteCloser, *bufio.Reader, <-chan error) {
	t.Helper()
	root := t.TempDir()
	scriptPath := filepath.Join(root, "script.json")
	// Provider scripts need complete replies; tests only state what matters.
	var steps []map[string]any
	if err := json.Unmarshal([]byte(script), &steps); err != nil {
		t.Fatal(err)
	}
	for _, step := range steps {
		reply := map[string]any{"text": "", "tool_calls": []any{}, "usage": map[string]any{"input_tokens": 0, "output_tokens": 0}, "stop_reason": "stop"}
		maps.Copy(reply, step["reply"].(map[string]any))
		step["reply"] = reply
	}
	complete, err := json.Marshal(steps)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(scriptPath, complete, 0o600); err != nil {
		t.Fatal(err)
	}
	config := harness.DefaultConfig()
	config.Workspace = root
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	config.Script = &scriptPath
	for _, change := range adjust {
		change(&config)
	}
	return serveTestApplication(t, config)
}

func serveTestApplication(t *testing.T, config harness.Config) (*Server, io.WriteCloser, *bufio.Reader, <-chan error) {
	t.Helper()
	app, err := harness.OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	return serveApplication(t, app)
}

func serveApplication(t *testing.T, app *harness.Application) (*Server, io.WriteCloser, *bufio.Reader, <-chan error) {
	t.Helper()
	config := app.Config()
	server := NewServer(app)
	controller := NewProxyController(app, config.StateDir)
	server.SetProxy(controller)
	inputReader, inputWriter := io.Pipe()
	outputReader, outputWriter := io.Pipe()
	done := make(chan error, 1)
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		done <- server.Serve(context.Background(), inputReader, outputWriter)
		_ = outputWriter.Close()
	}()
	t.Cleanup(func() {
		_ = inputWriter.Close()
		_ = inputReader.Close()
		_ = outputReader.Close()
		<-stopped // the session files are removed next
	})
	return server, inputWriter, bufio.NewReader(outputReader), done
}

func sendTestRequest(t *testing.T, writer io.Writer, request protocol.Request) {
	t.Helper()
	frame, err := protocol.Encode(request)
	if err != nil {
		t.Fatal(err)
	}
	frame = append(frame, '\n')
	if _, err := writer.Write(frame); err != nil {
		t.Fatal(err)
	}
}

func readTestFrame(t *testing.T, reader *bufio.Reader) map[string]any {
	t.Helper()
	frame, err := protocol.ReadFrame(reader)
	if err != nil {
		t.Fatal(err)
	}
	var decoded map[string]any
	if err := json.Unmarshal(frame, &decoded); err != nil {
		t.Fatal(err)
	}
	return decoded
}

func TestServerPromptConcurrentAndState(t *testing.T) {
	script := `[{"reply":{"text":"hello"},"delay_ms":150},{"reply":{"text":"second"}}]`
	_, input, output, _ := startTestServer(t, script)
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "1", Command: protocol.InitializeCommand{Version: 1}})
	init := readTestFrame(t, output)
	if init["id"] != "1" || init["result"] == nil {
		t.Fatalf("unexpected initialize reply: %#v", init)
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "2", Command: protocol.PromptCommand{Text: "hi"}})
	accepted := readTestFrame(t, output)
	for accepted["method"] == "event" { // the stores that initialize reports
		accepted = readTestFrame(t, output)
	}
	result, ok := accepted["result"].(map[string]any)
	if !ok || result["accepted"] != true {
		t.Fatalf("unexpected prompt reply: %#v", accepted)
	}
	// The second prompt is rejected while the delayed first turn runs.
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "3", Command: protocol.PromptCommand{Text: "again"}})
	sawBusy := false
	sawFinished := false
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) && !sawFinished {
		frame := readTestFrame(t, output)
		if frame["id"] == "3" {
			failure, _ := frame["error"].(map[string]any)
			message, _ := failure["message"].(string)
			if !strings.Contains(message, "turn is active") {
				t.Fatalf("unexpected concurrent prompt error: %#v", frame)
			}
			sawBusy = true
		}
		if method, _ := frame["method"].(string); method == "event" {
			params, _ := frame["params"].(map[string]any)
			event, _ := params["event"].(string)
			if event == "turn_finished" {
				sawFinished = true
			}
		}
	}
	if !sawBusy || !sawFinished {
		t.Fatalf("busy=%v finished=%v", sawBusy, sawFinished)
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "4", Command: protocol.PromptCommand{Text: "next"}})
	accepted = readTestFrame(t, output)
	if accepted["id"] != "4" || accepted["result"] == nil {
		// Skip events until the second prompt answer.
		for accepted["id"] != "4" {
			accepted = readTestFrame(t, output)
		}
	}
	// Drain until the second turn ends.
	nextEvent(t, output, "turn_finished")
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "5", Command: protocol.StateCommand{}})
	var state map[string]any
	for {
		frame := readTestFrame(t, output)
		if frame["id"] == "5" {
			state, _ = frame["result"].(map[string]any)
			break
		}
	}
	if state["history_entries"].(float64) < 4 {
		t.Fatalf("expected saved history entries, got %#v", state["history_entries"])
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "6", Command: protocol.ShutdownCommand{}})
}

func TestProxyHandlerPanicIsContained(t *testing.T) {
	key, err := LoadProxyKey(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	handler := func(context.Context, string, string, jsontext.Value) *Response {
		panic("handler exploded")
	}
	listener, err := StartListener(0, key, Handler(handler), DefaultLimits())
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Stop()
	request, err := http.NewRequest("GET", fmt.Sprintf("http://127.0.0.1:%d/v1/models", listener.Port()), nil)
	if err != nil {
		t.Fatal(err)
	}
	request.Header.Set("Authorization", "Bearer "+key.value)
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, response.Body)
	if response.StatusCode != 500 {
		t.Fatalf("status = %d, want 500", response.StatusCode)
	}
}

type blockingWrite struct {
	release chan struct{}
}

func (w blockingWrite) Write(p []byte) (int, error) {
	<-w.release
	return len(p), nil
}

func TestServerStalledClientIsBounded(t *testing.T) {
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace = root
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	app, err := harness.OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	server := NewServer(app)
	var input strings.Builder
	for index := 0; index < 300; index++ {
		frame, err := protocol.Encode(protocol.Request{JSONRPC: "2.0", ID: "id" + fmt.Sprint(index), Command: protocol.InitializeCommand{Version: 1}})
		if err != nil {
			t.Fatal(err)
		}
		input.Write(frame)
		input.WriteByte('\n')
	}
	writer := blockingWrite{release: make(chan struct{})}
	started := time.Now()
	err = server.Serve(context.Background(), strings.NewReader(input.String()), writer)
	close(writer.release)
	if !errors.Is(err, errConsumerStalled) {
		t.Fatalf("error = %v, want stalled consumer", err)
	}
	if elapsed := time.Since(started); elapsed > 8*time.Second {
		t.Fatalf("stalled client took %s", elapsed)
	}
}

func TestMaintenanceKeyAccountsAndGoal(t *testing.T) {
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.StateDir = filepath.Join(root, "state")
	config.Workspace = root
	options := MaintenanceOptions{Positionals: []string{"key", "openai"}}
	var output, diagnostics strings.Builder
	handled, err := RunMaintenance(context.Background(), &config, options, strings.NewReader("sk-test\n"), &output, &diagnostics)
	if err != nil || !handled {
		t.Fatalf("handled=%v err=%v", handled, err)
	}
	if !strings.Contains(diagnostics.String(), "API key saved as account-") {
		t.Fatalf("diagnostics %q", diagnostics.String())
	}
	output.Reset()
	options = MaintenanceOptions{Positionals: []string{"accounts", "openai"}}
	if _, err := RunMaintenance(context.Background(), &config, options, strings.NewReader(""), &output, &diagnostics); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(output.String(), `"kind":"api_key"`) || strings.Contains(output.String(), "sk-test") {
		t.Fatalf("account listing leaked or missed kind: %s", output.String())
	}
	session := "session-one"
	output.Reset()
	options = MaintenanceOptions{Positionals: []string{"goal", "start", "finish the task"}, Session: &session}
	if _, err := RunMaintenance(context.Background(), &config, options, strings.NewReader(""), &output, &diagnostics); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(output.String(), `"objective":"finish the task"`) {
		t.Fatalf("goal output %s", output.String())
	}
}

func TestBusyProxyPortIsNamed(t *testing.T) {
	key, err := LoadProxyKey(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	handler := func(context.Context, string, string, jsontext.Value) *Response {
		return jsonResponse(200, map[string]any{"ok": true})
	}
	first, err := StartListener(0, key, Handler(handler), DefaultLimits())
	if err != nil {
		t.Fatal(err)
	}
	defer first.Stop()
	_, err = StartListener(first.Port(), key, Handler(handler), DefaultLimits())
	if err == nil || !strings.Contains(err.Error(), "address already in use") {
		t.Fatalf("busy port error = %v", err)
	}
}

func openTestApplication(config harness.Config, resume *string) (Application, error) {
	app, err := harness.OpenApplication(config, "", resume)
	if err != nil {
		return nil, err
	}
	return app, nil
}
