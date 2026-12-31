//go:build unix

package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func debugOperation(arguments []string, timeout uint64, requests ...string) Operation {
	return Operation{Kind: OpDebug, Program: "/usr/bin/python3", Arguments: arguments,
		Messages: messages(requests...), TimeoutMS: timeout}
}

func debugHost(t *testing.T, name, script string) (string, Environment) {
	t.Helper()
	root := t.TempDir()
	put(t, root+"/"+name, script)
	return root, hostEnvironment(t, Profile{Workspace: root, AllowUnsandboxed: true})
}

func fixtureScript(t *testing.T) string {
	t.Helper()
	script, err := os.ReadFile("../../tests/fixtures/dap_adapter.py")
	if err != nil {
		t.Fatal(err)
	}
	return string(script)
}

func TestDebugFixtureSession(t *testing.T) {
	_, environment := debugHost(t, "adapter.py", fixtureScript(t))
	run := func(operation Operation) map[string]any {
		t.Helper()
		output, err := exec1(environment, operation)
		if err != nil {
			t.Fatal(err)
		}
		var value map[string]any
		if err := json.Unmarshal([]byte(output.Stdout), &value); err != nil {
			t.Fatal(err)
		}
		return value
	}
	value := run(debugOperation([]string{"adapter.py"}, 5000, `{"command":"initialize","arguments":{}}`,
		`{"command":"threads"}`, `{"command":"stackTrace","arguments":{"threadId":1}}`))
	responses := value["responses"].([]any)
	body := func(index int, key string) map[string]any {
		return responses[index].(map[string]any)["body"].(map[string]any)[key].([]any)[0].(map[string]any)
	}
	events := value["events"].([]any)
	if len(responses) != 3 || body(1, "threads")["name"] != "main" || body(2, "stackFrames")["line"] != float64(3) ||
		len(events) == 0 || events[0].(map[string]any)["event"] != "initialized" {
		t.Error(value)
	}
	failed := run(debugOperation([]string{"adapter.py"}, 5000, `{"command":"error"}`))["responses"].([]any)[0].(map[string]any)
	if failed["success"] != false || failed["message"] != "fixture failure" {
		t.Error(failed)
	}
	initialize := `{"command":"initialize"}`
	if _, err := exec1(environment, debugOperation([]string{"adapter.py", "malformed"}, 1000, initialize)); err == nil ||
		!strings.Contains(err.Error(), "deadline") && !strings.Contains(err.Error(), "frame") {
		t.Error(err)
	}
	_, err := exec1(environment, debugOperation([]string{"adapter.py", "garbage"}, 5000, initialize))
	wantError(t, err, "unsupported message")
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := environment.Execute(cancelled, debugOperation([]string{"adapter.py"}, 5000, initialize)); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	for _, operation := range []Operation{
		debugOperation([]string{"adapter.py"}, MaxCommandTimeoutMS+1, initialize),
		debugOperation([]string{"adapter.py"}, 5000, `{"arguments":{}}`),
		debugOperation([]string{strings.Repeat("x", maxAdapterArgumentLen+1)}, 1000, initialize),
		debugOperation(nil, 1000, strings.Split(strings.Repeat(initialize+";", MaxDebugRequests)+initialize, ";")...),
		{Kind: OpDebug, Program: "../../etc/passwd", Messages: messages(initialize), TimeoutMS: 1000},
	} {
		if _, err := exec1(environment, operation); err == nil {
			t.Error("accepted", operation.Program, len(operation.Messages))
		}
	}
}

const leakyAdapter = `
import os, subprocess, sys, time
child = subprocess.Popen(["/bin/sleep", "60"], stdin=subprocess.DEVNULL)
with open("pids", "w") as out:
    out.write(f"{os.getpid()} {child.pid}")
if "close" in sys.argv:
    os.close(0)
time.sleep(60)
`

func assertGone(t *testing.T, root string) {
	t.Helper()
	pids := strings.Fields(contents(root + "/pids"))
	if len(pids) != 2 {
		t.Fatal("the adapter did not start", pids)
	}
	for range 50 {
		running := false
		for _, text := range pids {
			pid, err := strconv.Atoi(text)
			if err != nil {
				t.Fatal(err)
			}
			status := contents("/proc/" + strconv.Itoa(pid) + "/stat")
			running = running || status != "" && !strings.Contains(status, ") Z ")
		}
		if !running {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Error("adapter or descendant still runs", pids)
}

func TestDebugAdapterCleanup(t *testing.T) {
	initialize := `{"command":"initialize"}`
	blob := func(size int) string {
		return `{"command":"initialize","arguments":{"blob":"` + strings.Repeat("x", size) + `"}}`
	}
	root, environment := debugHost(t, "leaky.py", leakyAdapter)
	for _, requests := range [][]string{{blob(1_100_000)}, {initialize, blob(1_100_000)}} {
		_, err := exec1(environment, debugOperation([]string{"leaky.py", ""}, 10_000, requests...))
		wantError(t, err, "too large")
		if _, err := os.Stat(root + "/pids"); err == nil {
			t.Fatal("an adapter started")
		}
	}
	large := make([]string, 8)
	for i := range large {
		large[i] = blob(900_000)
	}
	_, err := exec1(environment, debugOperation([]string{"leaky.py", "close"}, 10_000, large...))
	wantError(t, err, "input")
	assertGone(t, root)
	testutil.Check(t, os.Remove(root+"/pids"))

	_, err = exec1(environment, debugOperation([]string{"leaky.py", ""}, 500, initialize))
	wantError(t, err, "deadline")
	assertGone(t, root)
	testutil.Check(t, os.Remove(root+"/pids"))

	bystander := hostSleep(t)
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		for contents(root+"/pids") == "" && ctx.Err() == nil {
			time.Sleep(20 * time.Millisecond)
		}
		cancel()
	}()
	if _, err := environment.Execute(ctx, debugOperation([]string{"leaky.py", ""}, 10_000, initialize)); !errors.Is(err, ErrCancelled) {
		t.Error(err)
	}
	assertGone(t, root)
	if err := syscall.Kill(bystander, 0); err != nil {
		t.Error("the bystander stopped", err)
	}
}

// hostSleep starts a process that the sandbox does not own.
func hostSleep(t *testing.T) int {
	t.Helper()
	command := exec.Command("/bin/sleep", "20")
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		testutil.Check(t, command.Process.Kill())
		// Discarded on purpose: Wait reports the signal that stopped the process.
		_ = command.Wait()
	})
	return command.Process.Pid
}
