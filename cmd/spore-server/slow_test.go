package main

import (
	"bufio"
	"encoding/json/v2"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// silent accepts connections and never answers. count reports them.
func silent(t *testing.T) (url string, count func() int) {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	var mu sync.Mutex
	var open []net.Conn
	t.Cleanup(func() {
		_ = listener.Close()
		mu.Lock()
		defer mu.Unlock()
		for _, connection := range open {
			_ = connection.Close()
		}
	})
	go func() {
		for {
			connection, err := listener.Accept()
			if err != nil {
				return
			}
			mu.Lock()
			open = append(open, connection)
			mu.Unlock()
		}
	}()
	return "http://" + listener.Addr().String(), func() int {
		mu.Lock()
		defer mu.Unlock()
		return len(open)
	}
}

// served is one server process with an open request stream.
type served struct {
	t     *testing.T
	input io.WriteCloser
	lines chan map[string]any
	seen  []map[string]any
	done  func() error
	pid   int
}

func (c *cli) serve(reply string, env ...string) *served {
	c.t.Helper()
	c.env = env
	script := write(c.t, filepath.Join(c.root, "script.json"),
		`[{"reply":{"text":"`+reply+`","tool_calls":[],"stop_reason":"stop","usage":{"input_tokens":1,"output_tokens":1}}}]`)
	return c.start("--backend", "none", "--no-delegate", "--script", script,
		"--workspace", c.workspace, "--state-dir", c.state)
}

// start runs a server with args and initializes it.
func (c *cli) start(args ...string) *served {
	c.t.Helper()
	command := c.command(args...)
	input, err := command.StdinPipe()
	if err != nil {
		c.t.Fatal(err)
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		c.t.Fatal(err)
	}
	if err := command.Start(); err != nil {
		c.t.Fatal(err)
	}
	c.t.Cleanup(func() { _ = command.Process.Kill() })
	lines := make(chan map[string]any, 4096)
	read := make(chan struct{})
	go func() {
		defer close(read)
		defer close(lines)
		reader := bufio.NewReader(stdout)
		for {
			line, err := reader.ReadBytes('\n')
			if err != nil {
				return
			}
			var message map[string]any
			if json.Unmarshal(line, &message) == nil {
				lines <- message
			}
		}
	}()
	s := &served{t: c.t, input: input, lines: lines, pid: command.Process.Pid, done: func() error { <-read; return command.Wait() }}
	s.send("init", "initialize", `{"version":1}`)
	s.response("init")
	return s
}

func (s *served) send(id, method, params string) {
	s.t.Helper()
	if params == "" {
		params = "null"
	}
	_, err := io.WriteString(s.input, `{"jsonrpc":"2.0","id":"`+id+`","method":"`+method+`","params":`+params+"}\n")
	if err != nil {
		s.t.Fatal(err)
	}
}

// until reads until a message matches. Other messages stay in seen.
func (s *served) until(match func(map[string]any) bool) map[string]any {
	s.t.Helper()
	for i, message := range s.seen {
		if match(message) {
			s.seen = append(s.seen[:i], s.seen[i+1:]...)
			return message
		}
	}
	deadline := time.After(40 * time.Second)
	for {
		select {
		case message, ok := <-s.lines:
			if !ok {
				s.t.Fatal("the server closed", s.seen)
			}
			if match(message) {
				return message
			}
			s.seen = append(s.seen, message)
		case <-deadline:
			s.t.Fatal("no answer", s.seen)
		}
	}
}

func byID(id string) func(map[string]any) bool {
	return func(message map[string]any) bool { return message["id"] == id }
}

func (s *served) response(id string) map[string]any {
	s.t.Helper()
	return s.until(byID(id))
}

func (s *served) answered(id string) bool {
	for _, message := range s.seen {
		if byID(id)(message) {
			return true
		}
	}
	return false
}

func (s *served) turn(text string) {
	s.t.Helper()
	s.send("go", "prompt", `{"text":"`+text+`"}`)
	s.until(func(message map[string]any) bool {
		params, _ := message["params"].(map[string]any)
		return params["event"] == "turn_finished"
	})
}

func (s *served) stop() {
	s.t.Helper()
	s.send("stop", "shutdown", "")
	s.response("stop")
	_ = s.input.Close()
	if err := s.done(); err != nil {
		s.t.Fatal(err)
	}
}

func errorMessage(reply map[string]any) string {
	failure, _ := reply["error"].(map[string]any)
	message, _ := failure["message"].(string)
	return message
}

func accountsOf(t *testing.T, reply map[string]any) []any {
	t.Helper()
	value, _ := reply["result"].(map[string]any)
	accounts, ok := value["accounts"].([]any)
	if !ok {
		t.Fatal(reply)
	}
	return accounts
}

func addAccount(t *testing.T, state string) string {
	t.Helper()
	account, err := harness.CredentialStore(state).AddAccount(models.OpenCodeGo.CredentialID(), models.NewAPIKey("fixture-key"), nil)
	if err != nil {
		t.Fatal(err)
	}
	return account.ID
}

func TestSilentQuotaServerDoesNotDelayATurn(t *testing.T) {
	c := newCLI(t)
	addAccount(t, c.state)
	proxy, connections := silent(t)
	s := c.serve("turn done", "HTTPS_PROXY="+proxy)
	s.send("first", "usage", "")
	s.send("second", "usage", "")
	s.turn("hello")
	if s.answered("first") || s.answered("second") {
		t.Fatal("the lookup ended before the turn")
	}
	for _, id := range []string{"first", "second"} {
		accounts := accountsOf(t, s.response(id))
		if len(accounts) != 1 || accounts[0].(map[string]any)["quota_error"] == nil {
			t.Fatal(accounts)
		}
	}
	if connections() != 1 {
		t.Fatal("the requests did not share one lookup", connections())
	}
	s.stop()
}

func TestAccountRemovedDuringTheLookupIsNotReported(t *testing.T) {
	c := newCLI(t)
	id := addAccount(t, c.state)
	started := make(chan struct{})
	var once sync.Once
	proxy := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		once.Do(func() { close(started) })
		<-r.Context().Done()
	}))
	defer proxy.Close()
	s := c.serve("unused", "HTTPS_PROXY="+proxy.URL)
	s.send("usage", "usage", "")
	// Remove the account only after its quota request has started.
	select {
	case <-started:
	case <-time.After(10 * time.Second):
		t.Fatal("the quota request did not start")
	}
	s.send("logout", "logout_account", `{"provider":"`+models.OpenCodeGo.CredentialID()+`","account_id":"`+id+`"}`)
	if got := s.response("logout"); got["error"] != nil || s.answered("usage") {
		t.Fatal(got)
	}
	if accounts := accountsOf(t, s.response("usage")); len(accounts) != 0 {
		t.Fatal(accounts)
	}
	s.stop()
}

func TestSilentLoginServerLeavesTheLoopFree(t *testing.T) {
	c := newCLI(t)
	console, _ := silent(t)
	s := c.serve("turn done", "SPORE_OPENCODE_CONSOLE_URL="+console)
	s.send("login", "login", `{"provider":"opencode-go"}`)
	s.send("state", "state", "")
	if got := s.response("state"); got["error"] != nil || s.answered("login") {
		t.Fatal(got)
	}
	started := time.Now()
	s.send("cancel", "cancel", "")
	if got := s.response("login"); !strings.Contains(errorMessage(got), "login cancelled") || time.Since(started) > 5*time.Second {
		t.Fatal(got, time.Since(started))
	}
	s.turn("hello")
	s.stop()
}

func TestDeviceLoginPollingStaysCancellable(t *testing.T) {
	console := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if r.URL.Path == "/auth/device/code" {
			_, _ = io.WriteString(w, `{"device_code":"fixture-device","user_code":"ABCD-EFGH","verification_uri_complete":"/device?user_code=ABCD-EFGH","expires_in":600,"interval":5}`)
			return
		}
		w.WriteHeader(400)
		_, _ = io.WriteString(w, `{"error":"authorization_pending"}`)
	}))
	defer console.Close()
	c := newCLI(t)
	s := c.serve("unused", "SPORE_OPENCODE_CONSOLE_URL="+console.URL)
	s.send("login", "login", `{"provider":"opencode-go"}`)
	challenge, _ := s.response("login")["result"].(map[string]any)
	if challenge["method"] != "device" || challenge["user_code"] != "ABCD-EFGH" {
		t.Fatal(challenge)
	}
	s.send("cancel", "login_cancel", "")
	if got, _ := s.response("cancel")["result"].(map[string]any); got["requested"] != true {
		t.Fatal(got)
	}
	failed := s.until(func(message map[string]any) bool {
		params, _ := message["params"].(map[string]any)
		return params["status"] == "failed"
	})
	if message, _ := failed["params"].(map[string]any)["message"].(string); !strings.Contains(message, "login") {
		t.Fatal(failed)
	}
	s.stop()
}

func TestProxyThatDoesNotStopLeavesTheLoopFree(t *testing.T) {
	c := newCLI(t)
	// A Unix socket path is limited to about 100 bytes.
	short, err := os.MkdirTemp("/tmp", "spore-proxy-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(short) })
	c.state = filepath.Join(short, "state")
	directory := filepath.Join(harness.AuthDir(c.state), "api-proxy")
	if err := os.MkdirAll(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	// Another process owns the proxy and never answers the stop request.
	owner, err := os.OpenFile(filepath.Join(directory, "owner.lock"), os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, owner)
	if err := syscall.Flock(int(owner.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		t.Fatal(err)
	}
	control, err := net.Listen("unix", filepath.Join(directory, "control.sock"))
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, control)
	s := c.serve("unused")
	s.send("disable", "api_proxy", `{"action":"disable"}`)
	s.send("state", "state", "")
	if got := s.response("state"); got["error"] != nil {
		t.Fatal(got)
	}
	s.send("enable", "api_proxy", `{"action":"enable"}`)
	if got := s.response("enable"); errorMessage(got) != "the API proxy is stopping" || s.answered("disable") {
		t.Fatal(got)
	}
	if got := s.response("disable"); errorMessage(got) != "API proxy stop timed out" {
		t.Fatal(got)
	}
	s.stop()
}

func TestSlowGitProbeDoesNotDelayATurn(t *testing.T) {
	c := newCLI(t)
	bin := filepath.Join(c.root, "bin")
	if err := os.Mkdir(bin, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\nPATH=/usr/bin:/bin\nsleep 2\nexit 1\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	s := c.serve("turn done", "PATH="+bin+":/usr/bin:/bin")
	s.send("settings", "get_settings", "")
	s.turn("hello")
	if s.answered("settings") {
		t.Fatal("the settings reply ended before the turn")
	}
	got, _ := s.response("settings")["result"].(map[string]any)
	if _, ok := got["entries"].([]any); !ok {
		t.Fatal(got)
	}
	s.stop()
}

func TestServerRejectsDuplicateIDsAndShutsDown(t *testing.T) {
	s := newCLI(t).serve("unused")
	s.send("init", "state", "")
	if got := s.response("init"); got["error"] == nil {
		t.Fatal(got)
	}
	s.stop()
}
