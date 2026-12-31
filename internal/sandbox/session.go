package sandbox

import (
	"bufio"
	"context"
	"crypto/rand"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	MaxCodeBytes     = 64 * 1024
	maxSessionOutput = 256 * 1024
	maxSessionErrors = 64 * 1024
)

// Runtime is the program of a code session.
type Runtime string

const (
	RuntimeShell  Runtime = "sh"
	RuntimePython Runtime = "python"
)

// ParseRuntime accepts sh and python.
func ParseRuntime(name string) (Runtime, error) {
	if runtime := Runtime(name); runtime == RuntimeShell || runtime == RuntimePython {
		return runtime, nil
	}
	return "", denied("code worker runtime must be sh or python")
}

func (r Runtime) program() string {
	if r == RuntimePython {
		return "/usr/bin/python3"
	}
	return "/bin/sh"
}

func (r Runtime) launchArguments() []string {
	if r == RuntimePython {
		return []string{"-q", "-u", "-i"}
	}
	return nil
}

func (r Runtime) markerStatement(marker string) string {
	if r == RuntimePython {
		return "print(" + quote(marker) + ")"
	}
	return "echo " + marker
}

// CodeSession is a persistent interpreter.
type CodeSession interface {
	Runtime() Runtime
	Run(ctx context.Context, code string, timeoutMS uint64) (Output, error)
	Shutdown()
}

type errorBuffer struct {
	mu   sync.Mutex
	data []byte
}

func (b *errorBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.data = append(b.data, p[:min(len(p), maxSessionErrors-len(b.data))]...)
	return len(p), nil
}

func (b *errorBuffer) text() string {
	// Give the reader a moment for the output of the last command.
	time.Sleep(2 * time.Millisecond)
	b.mu.Lock()
	defer b.mu.Unlock()
	text := lossyUTF8(b.data)
	return strings.TrimSpace(strings.ReplaceAll(strings.ReplaceAll(text, ">>> ", ""), "... ", ""))
}

type codeSession struct {
	runtime Runtime
	// turn admits one run or one shutdown.
	turn    chan struct{}
	command *exec.Cmd
	input   *os.File
	output  *os.File
	reader  *bufio.Reader
	errors  errorBuffer
	exited  chan struct{}
	stopped bool
	release []func()
}

// startCodeSession takes the command and starts it in its own process group.
// The session stops when the lifetime of its environment ends. The release
// functions run once, at shutdown.
func startCodeSession(lifetime context.Context, runtime Runtime, command *exec.Cmd, release ...func()) (CodeSession, error) {
	session := &codeSession{runtime: runtime, command: command, turn: make(chan struct{}, 1), exited: make(chan struct{}), release: release}
	fail := func(err error) (CodeSession, error) {
		session.releaseAll()
		return nil, failed("code worker could not start: " + err.Error())
	}
	inputRead, inputWrite, err := os.Pipe()
	if err != nil {
		return fail(err)
	}
	defer cleanup.Close(inputRead)
	outputRead, outputWrite, err := os.Pipe()
	if err != nil {
		cleanup.Close(inputWrite)
		return fail(err)
	}
	defer cleanup.Close(outputWrite)
	command.Stdin, command.Stdout, command.Stderr = inputRead, outputWrite, &session.errors
	command.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	command.WaitDelay = time.Second
	session.input, session.output, session.reader = inputWrite, outputRead, bufio.NewReader(outputRead)
	if err := command.Start(); err != nil {
		cleanup.Close(inputWrite)
		cleanup.Close(outputRead)
		return fail(err)
	}
	unwatch, err := watch(command.Process.Pid)
	if err != nil {
		cleanup.Report(syscall.Kill(-command.Process.Pid, syscall.SIGKILL))
		cleanup.Report(command.Wait())
		cleanup.Close(inputWrite)
		cleanup.Close(outputRead)
		return fail(err)
	}
	session.release = append(session.release, unwatch)
	go func() {
		cleanup.Report(command.Wait())
		close(session.exited)
	}()
	context.AfterFunc(lifetime, session.Shutdown)
	return session, nil
}

func (s *codeSession) Runtime() Runtime { return s.runtime }

func (s *codeSession) releaseAll() {
	for _, release := range s.release {
		release()
	}
	s.release = nil
}

// stop kills the group. The caller holds the turn.
func (s *codeSession) stop() {
	if s.stopped {
		return
	}
	s.stopped = true
	cleanup.Close(s.input)
	cleanup.Report(syscall.Kill(-s.command.Process.Pid, syscall.SIGKILL))
	select {
	case <-s.exited:
	case <-time.After(2 * time.Second):
	}
	cleanup.Close(s.output)
}

// Shutdown waits for the current run and then stops the interpreter.
func (s *codeSession) Shutdown() {
	s.turn <- struct{}{}
	defer func() { <-s.turn }()
	s.stop()
	s.releaseAll()
}

// readLine reads one line and keeps at most limit bytes of it. It reports a
// line that is longer.
func readLine(reader *bufio.Reader, limit int) (line string, truncated bool, err error) {
	var collected []byte
	for {
		part, err := reader.ReadSlice('\n')
		if !truncated {
			keep := min(len(part), limit-len(collected))
			collected = append(collected, part[:keep]...)
			truncated = keep < len(part)
		}
		switch {
		case err == bufio.ErrBufferFull:
			continue
		case err == io.EOF && len(collected) == 0 && !truncated:
			return "", false, io.EOF
		case err != nil && err != io.EOF:
			return "", false, err
		}
		return lossyUTF8(collected), truncated, nil
	}
}

func cutAt(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	for limit > 0 && !utf8.RuneStart(text[limit]) {
		limit--
	}
	return text[:max(limit, 0)]
}

type collected struct {
	text      string
	truncated bool
	ended     bool // the output closed before the marker
}

// collect reads until the marker line or the output limit.
func (s *codeSession) collect(marker string) collected {
	var out strings.Builder
	for {
		line, over, err := readLine(s.reader, maxSessionOutput)
		if err != nil {
			return collected{ended: true}
		}
		if head, found := strings.CutSuffix(strings.TrimRight(line, "\n"), marker); found {
			room := maxSessionOutput - out.Len()
			out.WriteString(cutAt(head, room))
			return collected{text: out.String(), truncated: len(head) > room}
		}
		if over || out.Len()+len(line) > maxSessionOutput {
			out.WriteString(cutAt(line, maxSessionOutput-out.Len()))
			return collected{text: out.String(), truncated: true}
		}
		out.WriteString(line)
	}
}

func withDetail(message, detail string) error {
	if detail != "" {
		message += ": " + detail
	}
	return failed(message)
}

// ValidateCode bounds one persistent worker request before starting a runtime.
func ValidateCode(code string) error {
	if strings.TrimSpace(code) == "" || len(code) > MaxCodeBytes || strings.ContainsRune(code, '\r') {
		return denied("code must contain 1 to 65536 bytes without carriage returns")
	}
	return nil
}

// ValidateCodeTimeout checks the persistent worker deadline.
func ValidateCodeTimeout(timeoutMS uint64) error {
	if timeoutMS == 0 || timeoutMS > 60000 {
		return denied("code worker timeout must be 1 through 60000 milliseconds")
	}
	return nil
}

// Run sends the code and collects its output.
func (s *codeSession) Run(ctx context.Context, code string, timeoutMS uint64) (Output, error) {
	if err := ValidateCode(code); err != nil {
		return Output{}, err
	}
	if err := ValidateCodeTimeout(timeoutMS); err != nil {
		return Output{}, err
	}
	if ctx.Err() != nil {
		return Output{}, ErrCancelled
	}
	deadline := time.NewTimer(time.Duration(timeoutMS) * time.Millisecond)
	defer deadline.Stop()
	select {
	case s.turn <- struct{}{}:
	case <-ctx.Done():
		return Output{}, ErrCancelled
	case <-deadline.C:
		return Output{}, failed("code worker deadline exceeded while waiting for the session")
	}
	defer func() { <-s.turn }()
	if s.stopped {
		return Output{}, failed("code worker is stopped; reset the session")
	}
	var nonce [8]byte
	rand.Read(nonce[:])
	marker := fmt.Sprintf("__spore_done_%x", nonce)

	result := make(chan collected, 1)
	written := make(chan error, 1)
	payload := code + "\n" + s.runtime.markerStatement(marker) + "\n"
	// The reader runs during the write, so a full output pipe cannot block it.
	go func() { result <- s.collect(marker) }()
	go func() {
		_, err := s.input.WriteString(payload)
		written <- err
	}()
	for {
		select {
		case <-ctx.Done():
			s.stop()
			return Output{}, ErrCancelled
		case <-deadline.C:
			s.stop()
			return Output{}, withDetail("code worker deadline exceeded", s.errors.text())
		case err := <-written:
			if err != nil {
				s.stop()
				return Output{}, failed("code worker input closed")
			}
			written = nil
		case done := <-result:
			if done.ended {
				status := ""
				select {
				case <-s.exited:
					status = " with " + s.command.ProcessState.String()
				case <-time.After(100 * time.Millisecond):
				}
				detail := s.errors.text()
				s.stop()
				return Output{}, withDetail("code worker exited"+status, detail)
			}
			if done.truncated {
				s.stop()
			}
			return Output{Stdout: done.text, Stderr: s.errors.text(), Truncated: done.truncated}, nil
		}
	}
}
