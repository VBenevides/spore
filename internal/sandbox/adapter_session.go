// Persistent browser adapter sessions. The adapter keeps its state between
// commands and runs inside the sandbox.
package sandbox

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"maps"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

// AdapterSession is one running browser adapter.
type AdapterSession interface {
	// Exchange sends one reviewed command and returns its answer. Any failure
	// after the command is sent stops the adapter.
	Exchange(ctx context.Context, command jsontext.Value, timeoutMS uint64) (jsontext.Value, error)
	// Running reports whether the adapter can take another command.
	Running() bool
	Shutdown()
}

// AdapterHost is an environment that can keep a browser adapter running.
type AdapterHost interface {
	// mounts are host paths of the adapter runtime. The adapter sees them
	// read-only at the same paths.
	BrowserSession(operation Operation, mounts ...string) (AdapterSession, error)
}

type adapterSession struct {
	*codeSession
	profile *Profile
	// stale reports a reason to stop before the next command.
	stale func() error
}

func (s adapterSession) Running() bool {
	s.turn <- struct{}{}
	defer func() { <-s.turn }()
	if s.stopped {
		return false
	}
	select {
	case <-s.exited:
		return false
	default:
		return true
	}
}

func (s adapterSession) Exchange(ctx context.Context, command jsontext.Value, timeoutMS uint64) (jsontext.Value, error) {
	// The host cannot resolve a sandbox path, so a session takes no file URL.
	if url, ok := messageText(command, "url"); ok && strings.HasPrefix(strings.ToLower(url), "file:") {
		return nil, denied("browser sessions accept only http and https URLs")
	}
	if err := checkBrowserCommand(s.profile, command); err != nil {
		return nil, err
	}
	line, err := compactJSON(command)
	if err != nil {
		return nil, failed(err.Error())
	}
	if len(line) > maxBrowserLineBytes {
		return nil, denied("browser command is too large")
	}
	if err := checkAdapterTimeout("browser", timeoutMS); err != nil {
		return nil, err
	}
	select {
	case s.turn <- struct{}{}:
		defer func() { <-s.turn }()
	default:
		return nil, denied("browser adapter is busy")
	}
	if s.stopped {
		return nil, failed("browser adapter is not running")
	}
	if ctx.Err() != nil {
		return nil, ErrCancelled
	}
	if s.stale != nil {
		if err := s.stale(); err != nil {
			s.stop()
			return nil, err
		}
	}
	type result struct {
		value jsontext.Value
		err   error
	}
	done := make(chan result, 1)
	go func() {
		value, err := exchangeBrowserLine(s.input, s, append(line, '\n'))
		done <- result{value, err}
	}()
	deadline := time.NewTimer(time.Duration(timeoutMS) * time.Millisecond)
	defer deadline.Stop()
	var finished result
	select {
	case finished = <-done:
		if finished.err != nil {
			s.stop()
			// The adapter explains a failed start on its error stream.
			if text := s.errors.text(); text != "" {
				return nil, failed(finished.err.Error() + ": " + text[:min(len(text), 1000)])
			}
		}
		return finished.value, finished.err
	case <-ctx.Done():
		finished.err = ErrCancelled
	case <-deadline.C:
		finished.err = failed("browser session deadline exceeded")
	}
	s.stop()
	<-done
	return nil, finished.err
}

// exchangeBrowserLine writes one command and reads its status line.
func exchangeBrowserLine(input io.Writer, session adapterSession, line []byte) (jsontext.Value, error) {
	if _, err := input.Write(line); err != nil {
		return nil, failed("browser adapter input failed")
	}
	answer, over, err := readLine(session.reader, maxBrowserLineBytes)
	if err == io.EOF {
		return nil, failed("browser adapter closed the connection before answering")
	}
	if err != nil {
		return nil, failed(err.Error())
	}
	if over {
		return nil, denied("browser adapter response is too large")
	}
	value := jsontext.Value(strings.TrimRight(answer, " \t\r\n"))
	if !value.IsValid() {
		return nil, failed("browser adapter response is not valid JSON")
	}
	var status struct {
		OK jsontext.Value `json:"ok"`
	}
	if json.Unmarshal(value, &status) != nil || status.OK.Kind() != 't' && status.OK.Kind() != 'f' {
		return nil, denied("browser adapter response has no status")
	}
	return value, nil
}

func startAdapterSession(lifetime context.Context, profile *Profile, command *exec.Cmd, stale func() error, release ...func()) (AdapterSession, error) {
	session, err := startCodeSession(lifetime, "", command, release...)
	if err != nil {
		return nil, failed("browser adapter could not start: " + err.Error())
	}
	return adapterSession{session.(*codeSession), profile, stale}, nil
}

func (e *directEnvironment) BrowserSession(operation Operation, _ ...string) (AdapterSession, error) {
	done, err := e.life.enter()
	if err != nil {
		return nil, err
	}
	defer done()
	if !e.profile.AllowUnsandboxed {
		return nil, denied("browser sessions need a sandbox, and this backend has no isolation")
	}
	if err := checkAdapter("browser", operation.Program, operation.Arguments); err != nil {
		return nil, err
	}
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return nil, err
	}
	command := exec.Command(operation.Program, operation.Arguments...)
	command.Dir = e.profile.Workspace
	command.Env = []string{}
	for _, key := range slices.Sorted(maps.Keys(e.profile.Environment)) {
		command.Env = append(command.Env, key+"="+e.profile.Environment[key])
	}
	return startAdapterSession(e.life.context, &e.profile, command, nil, release)
}

func (e *bubblewrapEnvironment) BrowserSession(operation Operation, mounts ...string) (AdapterSession, error) {
	done, err := e.life.enter()
	if err != nil {
		return nil, err
	}
	defer done()
	if e.container != nil {
		return nil, denied("browser sessions need the bubblewrap runtime, and container backends refuse it")
	}
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return nil, err
	}
	empty, err := privateDirectory("", "spore-empty-")
	if err != nil {
		release()
		return nil, err
	}
	discard := func() {
		release()
		cleanup.RemoveAll(empty)
	}
	// As for a code worker, the mounts are fixed at startup.
	hidden, err := e.hiddenFiles()
	if err != nil {
		discard()
		return nil, err
	}
	var inner []string
	for _, mount := range mounts {
		inner = append(inner, "--ro-bind", mount, mount)
	}
	// The noexec wrapper maps this process to user 0, and Chromium refuses to
	// run its sandbox as that user.
	if e.noexec != "" {
		inner = append(inner, "--uid", strconv.Itoa(os.Getuid()), "--gid", strconv.Itoa(os.Getgid()))
	}
	inner = append(append(inner, "--chdir", "/workspace", "--", operation.Program), operation.Arguments...)
	command, closeCommand, err := e.command(empty, inner...)
	if err != nil {
		discard()
		return nil, err
	}
	defer closeCommand()
	// Chromium isolates its renderers with nested user namespaces, so this
	// process alone may create them. Commands keep --disable-userns.
	command.Args = slices.DeleteFunc(command.Args, func(argument string) bool { return argument == "--disable-userns" })
	return startAdapterSession(e.life.context, &e.profile, command, func() error {
		current, err := e.hiddenFiles()
		if err != nil {
			return err
		}
		if slices.ContainsFunc(current, func(file hiddenFile) bool { return !slices.Contains(hidden, file) }) {
			return denied("a secret file appeared or was replaced after this browser started; start a fresh browser")
		}
		return nil
	}, discard)
}
