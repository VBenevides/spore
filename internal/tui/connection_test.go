package tui

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestConnectionHelper(t *testing.T) {
	mode := os.Getenv("SPORE_CONNECTION_TEST_HELPER")
	if mode == "" {
		return
	}
	switch mode {
	case "stall":
		time.Sleep(time.Hour)
	case "invalid":
		fmt.Println("invalid")
		time.Sleep(time.Hour)
	case "incomplete":
		fmt.Print(`{"ready":true}`)
	case "failure":
		fmt.Fprintln(os.Stderr, "UNSANDBOXED: banner")
		fmt.Fprintln(os.Stderr, "spore-server: session does not exist")
		os.Exit(3)
	case "diagnostics":
		fmt.Fprintln(os.Stderr, strings.Repeat("é", 5000))
		fmt.Println(`{"ready":true}`)
	case "oversized-diagnostic":
		fmt.Fprintln(os.Stderr, strings.Repeat("x", 100000))
		fmt.Fprintln(os.Stderr, "after long line")
		fmt.Println(`{}`)
	case "big":
		b, _ := json.Marshal(map[string]string{"text": strings.Repeat("🦀é", 200000)})
		testutil.Write(t, os.Stdout, append(b, '\n'))
		fmt.Println(`{}`)
	case "echo":
		reader := bufio.NewReader(os.Stdin)
		for {
			b, e := protocol.ReadFrame(reader)
			if e != nil {
				break
			}
			r, e := protocol.DecodeRequest(b)
			if e != nil {
				break
			}
			reply, _ := protocol.Result(r.ID, map[string]string{"method": r.Command.Method()})
			testutil.Write(t, os.Stdout, append(reply, '\n'))
			if r.Command.Method() == "shutdown" {
				break
			}
		}
	}
	os.Exit(0)
}
func helperConnection(t *testing.T, mode string) (*Connection, <-chan ServerMessage) {
	t.Helper()
	cmd := exec.Command(os.Args[0], "-test.run=^TestConnectionHelper$")
	cmd.Env = append(os.Environ(), "SPORE_CONNECTION_TEST_HELPER="+mode, "GORACE=atexit_sleep_ms=0")
	limits := connectionLimits{50 * time.Millisecond, 100 * time.Millisecond, 150 * time.Millisecond, 100 * time.Millisecond}
	c, events, e := spawnConnection(cmd, limits)
	if e != nil {
		t.Fatal(e)
	}
	t.Cleanup(func() { _ = c.Close() })
	return c, events
}
func connectionMessage(t *testing.T, events <-chan ServerMessage) ServerMessage {
	t.Helper()
	select {
	case m, ok := <-events:
		if !ok {
			t.Fatal("events closed")
		}
		return m
	case <-time.After(5 * time.Second):
		t.Fatal("server did not answer")
		return ServerMessage{}
	}
}
func TestConnectionOrderedRequestsAndGracefulClose(t *testing.T) {
	c, events := helperConnection(t, "echo")
	for range 80 {
		if _, e := c.Send(protocol.StateCommand{}); e != nil {
			t.Fatal(e)
		}
	}
	for n := 1; n <= 80; n++ {
		_ = c.FlushPending()
		m := connectionMessage(t, events)
		if m.Frame == nil {
			t.Fatal(m)
		}
		var frame struct {
			ID string `json:"id"`
		}
		if json.Unmarshal(m.Frame, &frame) != nil || frame.ID != fmt.Sprint(n) {
			t.Fatal(n, string(m.Frame))
		}
	}
	if e := c.Close(); e != nil {
		t.Fatal(e)
	}
	if e := c.Close(); e != nil {
		t.Fatal(e)
	}
	if _, e := c.Send(protocol.StateCommand{}); e == nil {
		t.Fatal("send after close")
	}
}
func TestConnectionStalledWriterNeverBlocksSend(t *testing.T) {
	c, events := helperConnection(t, "stall")
	start := time.Now()
	failed := false
	for range 200 {
		_, e := c.Send(protocol.PromptCommand{Text: strings.Repeat("x", 20000)})
		if e != nil {
			if e.Error() != "client request queue is full" && e.Error() != "server input disconnected" {
				t.Fatal(e)
			}
			failed = true
			break
		}
	}
	if !failed || time.Since(start) > time.Second {
		t.Fatal("unbounded send", time.Since(start))
	}
	for {
		if m := connectionMessage(t, events); m.Closed != "" {
			if m.Closed != "cannot write to server" {
				t.Fatal(m)
			}
			break
		}
	}
	start = time.Now()
	if e := c.Close(); e == nil || !strings.Contains(e.Error(), "shutdown deadline") {
		t.Fatal(e)
	}
	if time.Since(start) > time.Second {
		t.Fatal("unbounded close")
	}
}
func TestConnectionBadFramesAndUnicode(t *testing.T) {
	for _, mode := range []string{"invalid", "incomplete", "big"} {
		t.Run(mode, func(t *testing.T) {
			c, events := helperConnection(t, mode)
			first := connectionMessage(t, events)
			switch mode {
			case "invalid":
				if first.Closed != "invalid JSON from server" {
					t.Fatal(first)
				}
			case "incomplete":
				if first.Closed == "" || first.Frame != nil {
					t.Fatal(first)
				}
			case "big":
				if len(first.Frame) < 1024*1024 || !first.Frame.IsValid() {
					t.Fatal("large Unicode frame lost")
				}
				if m := connectionMessage(t, events); strings.TrimSpace(string(m.Frame)) != "{}" {
					t.Fatal(m)
				}
			}
			_ = c.Close()
		})
	}
}
func TestConnectionDiagnosticsBoundedAndExplainExit(t *testing.T) {
	c, events := helperConnection(t, "failure")
	for {
		m := connectionMessage(t, events)
		if m.Closed != "" {
			break
		}
	}
	e := c.Close()
	if e == nil || !strings.Contains(e.Error(), "session does not exist") {
		t.Fatal(e)
	}
	c, events = helperConnection(t, "diagnostics")
	for {
		m := connectionMessage(t, events)
		if m.Closed != "" {
			break
		}
	}
	_ = c.Close()
	if len(c.startup) > 8192 {
		t.Fatal(len(c.startup))
	}
	tail := c.DiagnosticTail()
	if len(tail) == 0 || len([]rune(tail[len(tail)-1])) != 400 {
		t.Fatal("unbounded tail")
	}
	c, events = helperConnection(t, "oversized-diagnostic")
	for {
		m := connectionMessage(t, events)
		if len(m.Diagnostic) > 65536 {
			t.Fatal("unbounded diagnostic")
		}
		if m.Closed != "" {
			break
		}
	}
	_ = c.Close()
	if !strings.Contains(c.FailureDetail(), "after long line") {
		t.Fatal("failed to drain oversized line")
	}
}
func TestConnectionQueueCapAndDisconnect(t *testing.T) {
	c := &Connection{tx: make(chan []byte, 1)}
	for range 65 {
		if _, e := c.Send(protocol.StateCommand{}); e != nil {
			t.Fatal(e)
		}
	}
	if !c.HasPending() {
		t.Fatal("missing pending")
	}
	if _, e := c.Send(protocol.StateCommand{}); e == nil || e.Error() != "client request queue is full" {
		t.Fatal(e)
	}
	for n := 1; n <= 65; n++ {
		frame := <-c.tx
		var r map[string]jsontext.Value
		_ = json.Unmarshal(frame, &r)
		if string(r["id"]) != fmt.Sprintf(`"%d"`, n) {
			t.Fatal(string(frame))
		}
		if e := c.FlushPending(); e != nil {
			t.Fatal(e)
		}
	}
	c.writerFailed = true
	if e := c.FlushPending(); e == nil || e.Error() != "server input disconnected" {
		t.Fatal(e)
	}
}
