package tui

import (
	"bufio"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// ServerMessage carries exactly one frame, diagnostic, or close reason.
// Frames remain raw JSON so newer server fields are preserved without losing
// integer precision. Diagnostic text must be sanitized before display.
type ServerMessage struct {
	Frame      jsontext.Value
	Diagnostic string
	Closed     string
}

const maxPendingRequests = 64

type connectionLimits struct{ write, writerClose, processClose, diagnosticClose time.Duration }

var defaultConnectionLimits = connectionLimits{3 * time.Second, 4 * time.Second, 10 * time.Second, 250 * time.Millisecond}

// closeQuietly closes handles whose close cannot lose data: read-only files,
// directory handles, pipe ends and files already synced or abandoned. The
// terminal owns the screen, so a failure has no useful place to go.
func closeQuietly(closers ...io.Closer) {
	for _, closer := range closers {
		_ = closer.Close()
	}
}

// Connection owns a server child and its three pipes. Send never waits for the
// server to read input. Call FlushPending on UI ticks while HasPending is true.
// Close is mandatory; it stops all owned I/O goroutines and reaps the child.
type Connection struct {
	mu                                                   sync.Mutex
	tx                                                   chan []byte
	pending                                              [][]byte
	nextID                                               uint64
	closing, writerFailed                                bool
	cmd                                                  *exec.Cmd
	input, output, diagnostics                           *os.File
	events                                               chan ServerMessage
	stop                                                 chan struct{}
	writerDone, readerDone, diagnosticsDone, processDone chan struct{}
	processErr                                           error // written before processDone closes
	limits                                               connectionLimits
	closeOnce                                            sync.Once
	closeErr                                             error
	diagnosticMu                                         sync.Mutex
	startupFinished                                      bool
	startup                                              string
	tail                                                 []string
}

func SpawnConnection(program string, args []string) (*Connection, <-chan ServerMessage, error) {
	return spawnConnection(exec.Command(program, args...), defaultConnectionLimits)
}
func SpawnSSHConnection(host, program string, args []string) (*Connection, <-chan ServerMessage, error) {
	cmd, e := SSHCommand(host, program, args)
	if e != nil {
		return nil, nil, e
	}
	return spawnConnection(cmd, defaultConnectionLimits)
}
func spawnConnection(cmd *exec.Cmd, limits connectionLimits) (*Connection, <-chan ServerMessage, error) {
	var files []*os.File
	pipe := func() (*os.File, *os.File, error) {
		r, w, e := os.Pipe()
		if e == nil {
			files = append(files, r, w)
		}
		return r, w, e
	}
	inputRead, inputWrite, e := pipe()
	if e != nil {
		return nil, nil, e
	}
	outputRead, outputWrite, e := pipe()
	if e != nil {
		for _, f := range files {
			closeQuietly(f)
		}
		return nil, nil, e
	}
	errorRead, errorWrite, e := pipe()
	if e != nil {
		for _, f := range files {
			closeQuietly(f)
		}
		return nil, nil, e
	}
	cmd.Stdin, cmd.Stdout, cmd.Stderr = inputRead, outputWrite, errorWrite
	if e = cmd.Start(); e != nil {
		for _, f := range files {
			closeQuietly(f)
		}
		return nil, nil, e
	}
	// Parent readers own their pipes, so Cmd.Wait cannot close them before drain.
	closeQuietly(inputRead, outputWrite, errorWrite)
	c := &Connection{tx: make(chan []byte, 64), cmd: cmd, input: inputWrite, output: outputRead, diagnostics: errorRead, events: make(chan ServerMessage, 64), stop: make(chan struct{}), writerDone: make(chan struct{}), readerDone: make(chan struct{}), diagnosticsDone: make(chan struct{}), processDone: make(chan struct{}), limits: limits}
	go func() { c.processErr = cmd.Wait(); close(c.processDone) }()
	go c.readServer()
	go c.readDiagnostics()
	go c.writeRequests()
	return c, c.events, nil
}
func (c *Connection) emit(m ServerMessage) bool {
	select {
	case c.events <- m:
		return true
	case <-c.stop:
		return false
	}
}
func (c *Connection) readServer() {
	defer close(c.readerDone)
	reader := bufio.NewReader(c.output)
	for {
		b, e := protocol.ReadFrame(reader)
		if e != nil {
			reason := e.Error()
			if errors.Is(e, io.EOF) {
				reason = "server exited"
			}
			c.emit(ServerMessage{Closed: reason})
			return
		}
		frame := jsontext.Value(b)
		checked := protocol.Trace(protocol.TraceProtocol)
		valid := frame.IsValid()
		checked()
		if !valid {
			c.emit(ServerMessage{Closed: "invalid JSON from server"})
			return
		}
		c.diagnosticMu.Lock()
		c.startupFinished = true
		c.diagnosticMu.Unlock()
		if !c.emit(ServerMessage{Frame: frame}) {
			return
		}
	}
}

// diagnosticLine drains even oversized stderr lines, but retains at most 64KiB.
func diagnosticLine(reader *bufio.Reader) (string, error) {
	var b []byte
	for {
		part, e := reader.ReadSlice('\n')
		remaining := 65536 - len(b)
		if remaining > 0 {
			b = append(b, part[:min(remaining, len(part))]...)
		}
		if e == bufio.ErrBufferFull {
			continue
		}
		if e == io.EOF && len(b) > 0 {
			return string(b), nil
		}
		return string(b), e
	}
}
func (c *Connection) readDiagnostics() {
	defer close(c.diagnosticsDone)
	reader := bufio.NewReader(c.diagnostics)
	for {
		line, e := diagnosticLine(reader)
		if e != nil {
			return
		}
		line = strings.ToValidUTF8(line, "�")
		c.diagnosticMu.Lock()
		if !c.startupFinished && len(c.startup) < 8192 {
			for _, r := range line {
				if len(c.startup)+utf8.RuneLen(r) > 8192 {
					break
				}
				c.startup += string(r)
			}
		}
		for _, text := range strings.Split(line, "\n") {
			text = strings.TrimSpace(text)
			if text == "" {
				continue
			}
			r := []rune(text)
			if len(r) > 400 {
				text = string(r[:400])
			}
			c.tail = append(c.tail, text)
			if len(c.tail) > 8 {
				c.tail = c.tail[len(c.tail)-8:]
			}
		}
		c.diagnosticMu.Unlock()
		if !c.emit(ServerMessage{Diagnostic: line}) {
			return
		}
	}
}
func (c *Connection) writeRequests() {
	defer close(c.writerDone)
	defer closeQuietly(c.input)
	for {
		select {
		case <-c.stop:
			return
		case frame, ok := <-c.tx:
			if !ok {
				return
			}
			err := c.input.SetWriteDeadline(time.Now().Add(c.limits.write))
			if err == nil {
				for len(frame) > 0 {
					n, e := c.input.Write(frame)
					frame = frame[n:]
					if e != nil {
						err = e
						break
					}
					if n == 0 {
						err = io.ErrShortWrite
						break
					}
				}
			}
			if err != nil {
				c.mu.Lock()
				c.writerFailed = true
				c.mu.Unlock()
				c.emit(ServerMessage{Closed: "cannot write to server"})
				return
			}
		}
	}
}

// Send returns the monotonically increasing request ID, or a bounded queue error.
func (c *Connection) Send(command protocol.Command) (string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closing {
		return "", errors.New("connection is closed")
	}
	return c.sendLocked(command)
}
func (c *Connection) sendLocked(command protocol.Command) (string, error) {
	if c.nextID == ^uint64(0) {
		return "", errors.New("request ID space exhausted")
	}
	c.nextID++
	id := strconv.FormatUint(c.nextID, 10)
	frame, e := protocol.Encode(protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	if e != nil {
		return "", e
	}
	if len(c.pending) >= maxPendingRequests {
		return "", errors.New("client request queue is full")
	}
	if c.writerFailed {
		c.pending = nil
		return "", errors.New("server input disconnected")
	}
	c.pending = append(c.pending, append(frame, '\n'))
	return id, c.flushLocked()
}
func (c *Connection) flushLocked() error {
	if c.writerFailed {
		c.pending = nil
		return errors.New("server input disconnected")
	}
	for len(c.pending) > 0 {
		select {
		case c.tx <- c.pending[0]:
			c.pending[0] = nil
			c.pending = c.pending[1:]
		default:
			return nil
		}
	}
	return nil
}
func (c *Connection) FlushPending() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closing {
		return errors.New("connection is closed")
	}
	return c.flushLocked()
}
func (c *Connection) HasPending() bool { c.mu.Lock(); defer c.mu.Unlock(); return len(c.pending) > 0 }
func (c *Connection) FailureDetail() string {
	c.diagnosticMu.Lock()
	defer c.diagnosticMu.Unlock()
	if len(c.tail) > 0 {
		return Sanitize(strings.TrimSpace(strings.Join(c.tail[max(0, len(c.tail)-3):], "; ")))
	}
	return Sanitize(strings.TrimSpace(c.startup))
}
func (c *Connection) DiagnosticTail() []string {
	c.diagnosticMu.Lock()
	defer c.diagnosticMu.Unlock()
	return append([]string(nil), c.tail...)
}
func waitConnection(done <-chan struct{}, timeout time.Duration) bool {
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case <-done:
		return true
	case <-timer.C:
		return false
	}
}
func (c *Connection) Close() error { c.closeOnce.Do(c.close); return c.closeErr }
func (c *Connection) close() {
	c.mu.Lock()
	_, _ = c.sendLocked(protocol.ShutdownCommand{})
	c.closing = true
	c.mu.Unlock()
	// Transfer pending frames without ever blocking the UI's Send path. The
	// shutdown path itself is bounded and may discard frames if the writer stalled.
	deadline := time.Now().Add(c.limits.writerClose)
	for time.Now().Before(deadline) {
		c.mu.Lock()
		_ = c.flushLocked()
		empty := len(c.pending) == 0
		if empty {
			close(c.tx)
		}
		c.mu.Unlock()
		if empty {
			break
		}
		select {
		case <-c.writerDone:
		case <-time.After(time.Millisecond):
		}
	}
	if !waitConnection(c.writerDone, max(0, time.Until(deadline))) {
		_ = c.input.Close()
	}
	completed := waitConnection(c.processDone, c.limits.processClose)
	if !completed {
		_ = c.cmd.Process.Kill()
		<-c.processDone
		c.closeErr = errors.New("server shutdown deadline exceeded")
	}
	_ = waitConnection(c.diagnosticsDone, c.limits.diagnosticClose)
	// The server prints this line at exit, after the screen is restored.
	if os.Getenv("SPORE_UI_TIMING") == "1" {
		for _, line := range c.DiagnosticTail() {
			if strings.HasPrefix(line, "server timing:") {
				fmt.Fprintln(os.Stderr, line)
			}
		}
	}
	// Readers blocked on a full UI queue must also stop when nobody draws anymore.
	close(c.stop)
	closeQuietly(c.input, c.output, c.diagnostics)
	<-c.writerDone
	<-c.readerDone
	<-c.diagnosticsDone
	close(c.events)
	if c.closeErr == nil && c.processErr != nil {
		detail := c.FailureDetail()
		if detail == "" {
			c.closeErr = fmt.Errorf("server exited with %w", c.processErr)
		} else {
			c.closeErr = fmt.Errorf("server exited with %w: %s", c.processErr, detail)
		}
	}
}
