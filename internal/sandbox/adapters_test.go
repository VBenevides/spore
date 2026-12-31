package sandbox

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func adapter(t *testing.T, path, body string) string {
	t.Helper()
	write(t, path, "#!/bin/sh\n"+body+"\n", 0o700)
	return path
}

func frameLine(body string) string {
	return fmt.Sprintf("printf 'Content-Length: %d\\r\\n\\r\\n%%s' '%s'", len(body), body)
}

func messages(values ...string) []jsontext.Value {
	out := make([]jsontext.Value, len(values))
	for i, value := range values {
		out[i] = jsontext.Value(value)
	}
	return out
}

func wantError(t *testing.T, err error, part string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), part) {
		t.Fatalf("error %v, want %q", err, part)
	}
}

func TestDebugAdapterSession(t *testing.T) {
	workspace, profile := fixture(t)
	event := `{"type":"event","event":"initialized"}`
	response := `{"type":"response","success":true}`
	good := adapter(t, workspace+"/dap", frameLine(event)+"\n"+frameLine(response)+"\nexec /bin/cat >/dev/null")
	for _, backend := range []string{"none", "bubblewrap"} {
		t.Run(backend, func(t *testing.T) {
			environment := create(t, backend, profile)
			program := good
			if backend == "bubblewrap" {
				program = "/workspace/dap"
				// The adapter is checked inside the sandbox.
			}
			operation := Operation{Kind: OpDebug, Program: program, TimeoutMS: 5000,
				Messages: messages(`{"command":"threads"}`)}
			output, err := exec1(environment, operation)
			if err != nil {
				t.Fatal(err)
			}
			if want := `{"events":[` + event + `],"responses":[` + response + `]}`; output.Stdout != want {
				t.Fatalf("output %s", output.Stdout)
			}
		})
	}
}

func TestDebugAdapterRefusals(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "none", profile)
	run := func(program string, timeout uint64, requests ...string) error {
		_, err := exec1(environment, Operation{Kind: OpDebug, Program: program, TimeoutMS: timeout,
			Messages: messages(requests...)})
		return err
	}
	request := `{"command":"threads"}`
	good := adapter(t, workspace+"/ok", "exit 0")
	wantError(t, run("relative", 1000, request), "absolute path")
	wantError(t, run(workspace+"/../work/ok", 1000, request), "absolute path")
	wantError(t, run(workspace+"/absent", 1000, request), "not readable")
	wantError(t, run(good, 1000), "1 to 24 requests")
	wantError(t, run(good, 1000, `{}`), "needs a command")
	wantError(t, run(good, 0, request), "timeout")
	wantError(t, run(good, 2000, request), "closed")
	for name, body := range map[string]string{
		"no length header":        "printf '\\r\\n'",
		"duplicate length header": "printf 'Content-Length: 2\\r\\nContent-Length: 2\\r\\n\\r\\n{}'",
		"size is invalid":         "printf 'Content-Length: 2000000\\r\\n\\r\\n'",
		"truncated":               "printf 'Content-Length: 9\\r\\n\\r\\n{}'",
		"not valid JSON":          "printf 'Content-Length: 1\\r\\n\\r\\nx'",
		"unsupported message":     frameLine(`{"type":"request"}`),
		"header is too large":     "while :; do printf 'X: y\\n'; done",
		"deadline exceeded":       "/bin/cat >/dev/null",
	} {
		timeout := uint64(5000)
		if name == "deadline exceeded" {
			timeout = 200
		}
		// Keep stdin open until the harness sends its request. Close stdout so
		// incomplete frames still report EOF instead of waiting for a timeout.
		body += "\nexec 1>&-\nexec /bin/cat >/dev/null"
		wantError(t, run(adapter(t, workspace+"/bad", body), timeout, request), name)
	}
}

func TestAdapterStopsDescendantsAndCancels(t *testing.T) {
	workspace, profile := fixture(t)
	environment := create(t, "none", profile)
	// The child holds the output pipe open after the adapter.
	program := adapter(t, workspace+"/spawn", "/bin/sleep 30 &\necho $! > child\nwait")
	ctx, cancel := context.WithTimeout(context.Background(), 500*time.Millisecond)
	defer cancel()
	_, err := environment.Execute(ctx, Operation{Kind: OpDebug, Program: program, TimeoutMS: 20_000,
		Messages: messages(`{"command":"threads"}`)})
	if err != ErrCancelled {
		t.Fatal(err)
	}
	data, err := os.ReadFile(workspace + "/child")
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(data)))
	if err != nil {
		t.Fatal(err)
	}
	for start := time.Now(); syscall.Kill(pid, 0) == nil; {
		status, _ := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
		if strings.Contains(string(status), ") Z ") {
			return
		}
		if time.Since(start) > 3*time.Second {
			t.Fatal("descendant survived")
		}
	}
}

func TestBrowserAdapterSession(t *testing.T) {
	workspace, profile := fixture(t)
	program := adapter(t, workspace+"/browse", "while read -r line; do printf '{\"ok\":true,\"saw\":%s}\\n' \"$line\"; done")

	_, err := create(t, "none", profile).(AdapterHost).BrowserSession(Operation{Program: program})
	wantError(t, err, "need a sandbox")

	allowed := profile
	allowed.AllowUnsandboxed = true
	host := create(t, "none", allowed).(AdapterHost)
	exchange := func(ctx context.Context, program, command string) (string, error) {
		session, err := host.BrowserSession(Operation{Program: program})
		if err != nil {
			t.Fatal(err)
		}
		defer session.Shutdown()
		value, err := session.Exchange(ctx, jsontext.Value(command), 5000)
		return string(value), err
	}
	value, err := exchange(context.Background(), program, `{ "command": "navigate", "url": "https://x/" }`)
	if err != nil || value != `{"ok":true,"saw":{"command":"navigate","url":"https://x/"}}` {
		t.Fatal(value, err)
	}

	for command, part := range map[string]string{
		`{"command":"upload"}`:                                          "reviewed set",
		`{"command":"navigate","url":"ftp://x/"}`:                       "scheme",
		`{"command":"navigate","url":"https://u:p@x/"}`:                 "credentials",
		`{"command":"navigate","url":"https://x/ y"}`:                   "whitespace",
		`{"command":"navigate","url":"file:///etc/hostname"}`:           "only http and https",
		`{"command":"click","selector":""}`:                             "selector",
		`{"command":"type","text":"` + strings.Repeat("x", 4097) + `"}`: "4096",
	} {
		_, err := exchange(context.Background(), program, command)
		wantError(t, err, part)
	}

	for part, body := range map[string]string{
		"no status":        "read -r line; echo '{\"ok\":1}'",
		"not valid JSON":   "read -r line; echo nope",
		"before answering": "read -r line",
		"too large":        "read -r line; /usr/bin/head -c 300000 /dev/zero | /usr/bin/tr '\\0' x; echo",
	} {
		_, err := exchange(context.Background(), adapter(t, workspace+"/bad", body), `{"command":"read"}`)
		wantError(t, err, part)
	}

	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := exchange(cancelled, program, `{"command":"read"}`); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
}
