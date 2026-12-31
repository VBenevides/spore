// Bounded debugger and browser adapter sessions. The adapter is a reviewed
// executable that runs inside the sandbox.
package sandbox

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

// Adapter session limits.
const (
	MaxDebugRequests      = 24
	MaxBrowserTextBytes   = 4096
	maxDebugFrameBytes    = 1 << 20
	maxDebugSessionBytes  = 16 << 20
	maxDebugEvents        = 128
	maxBrowserLineBytes   = 256 << 10
	maxAdapterArguments   = 32
	maxAdapterArgumentLen = 1024
)

// BrowserCommands are the actions that a browser session may send.
var BrowserCommands = []string{"navigate", "read", "screenshot", "click", "type", "evaluate", "wait", "close"}

func checkAdapter(kind, program string, arguments []string) error {
	// A reviewed executable, not workspace content: absolute, without a shell
	// metacharacter or a parent reference.
	if !strings.HasPrefix(program, "/") || len(program) > 1024 ||
		strings.ContainsFunc(program, func(r rune) bool { return r <= ' ' || r > '~' || strings.ContainsRune("'\"$`;|&<>()", r) }) ||
		slices.Contains(strings.Split(program, "/"), "..") {
		return denied(kind + " adapter path must be an absolute path without shell metacharacters")
	}
	if info, err := os.Stat(program); err != nil || !info.Mode().IsRegular() {
		return denied(kind + " adapter is not readable")
	}
	if len(arguments) > maxAdapterArguments || slices.ContainsFunc(arguments, func(argument string) bool {
		return len(argument) > maxAdapterArgumentLen || strings.ContainsRune(argument, 0)
	}) {
		return denied(kind + " adapter arguments are invalid")
	}
	return nil
}

func checkAdapterTimeout(kind string, timeoutMS uint64) error {
	if timeoutMS == 0 || timeoutMS > MaxCommandTimeoutMS {
		return denied(kind + " timeout must be 1 through " + strconv.Itoa(MaxCommandTimeoutMS) + " milliseconds")
	}
	return nil
}

// runAdapter starts the adapter in its own process group and runs one exchange
// with it under the deadline. The whole group ends with the call.
func runAdapter(ctx, lifetime context.Context, profile *Profile, kind, program string, arguments []string,
	timeoutMS uint64, exchange func(io.Writer, *bufio.Reader) (any, error)) (Output, error) {
	if ctx.Err() != nil || lifetime.Err() != nil {
		return Output{}, ErrCancelled
	}
	command := exec.Command(program, arguments...)
	command.Dir = profile.Workspace
	command.Env = []string{}
	for _, key := range slices.Sorted(maps.Keys(profile.Environment)) {
		command.Env = append(command.Env, key+"="+profile.Environment[key])
	}
	startFailure := func(err error) (Output, error) {
		return Output{}, failed(kind + " adapter could not start: " + err.Error())
	}
	stdin, err := command.StdinPipe()
	if err != nil {
		return startFailure(err)
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		cleanup.Close(stdin)
		return startFailure(err)
	}
	group, err := start(command, profile.Limits)
	if err != nil {
		cleanup.Close(stdin)
		cleanup.Close(stdout)
		return Output{}, err
	}
	defer group.close()
	pid := command.Process.Pid
	unwatch, err := watch(pid)
	stop := func() {
		cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
		cleanup.Report(command.Process.Kill())
		// A process that left the group cannot hold the exchange open.
		cleanup.Close(stdin)
		cleanup.Close(stdout)
	}
	if err != nil {
		stop()
		cleanup.Report(command.Wait())
		return Output{}, err
	}
	defer unwatch()

	type result struct {
		value any
		err   error
	}
	done := make(chan result, 1)
	go func() {
		value, err := exchange(stdin, bufio.NewReader(stdout))
		done <- result{value, err}
	}()
	deadline := time.NewTimer(time.Duration(timeoutMS) * time.Millisecond)
	defer deadline.Stop()
	var finished result
	received := false
	select {
	case finished = <-done:
		received = true
	case <-ctx.Done():
		finished.err = ErrCancelled
	case <-lifetime.Done():
		finished.err = ErrCancelled
	case <-deadline.C:
		finished.err = failed(kind + " session deadline exceeded")
	}
	stop()
	if !received {
		<-done
	}
	cleanup.Report(command.Wait())
	if finished.err != nil {
		return Output{}, finished.err
	}
	text, err := json.Marshal(finished.value, jsontext.AllowInvalidUTF8(true), json.Deterministic(true))
	if err != nil {
		return Output{}, failed(err.Error())
	}
	return Output{Stdout: string(text)}, nil
}

func messageText(message jsontext.Value, name string) (string, bool) {
	var members map[string]jsontext.Value
	if json.Unmarshal(message, &members) != nil {
		return "", false
	}
	var text string
	raw := members[name]
	if raw.Kind() != '"' || json.Unmarshal(raw, &text) != nil {
		return "", false
	}
	return text, true
}

func compactJSON(value jsontext.Value) ([]byte, error) {
	compacted := value.Clone()
	err := compacted.Compact()
	return compacted, err
}

func readHeaderLine(reader *bufio.Reader) (string, error) {
	var line []byte
	for {
		b, err := reader.ReadByte()
		if err != nil {
			return "", failed("debug adapter closed the connection")
		}
		if b == '\n' {
			return string(line), nil
		}
		if b != '\r' {
			line = append(line, b)
		}
		if len(line) > 1024 {
			return "", denied("debug adapter header is too large")
		}
	}
}

func readDebugFrame(reader *bufio.Reader) (jsontext.Value, error) {
	length := -1
	// Bound the header block as well as each line.
	for headers := 0; ; headers++ {
		line, err := readHeaderLine(reader)
		if err != nil {
			return nil, err
		}
		if line == "" {
			break
		}
		if headers >= 32 {
			return nil, denied("debug adapter header is too large")
		}
		value, found := strings.CutPrefix(line, "Content-Length:")
		if !found {
			continue
		}
		if length >= 0 {
			return nil, denied("debug adapter sent a duplicate length header")
		}
		number, err := strconv.ParseUint(strings.TrimSpace(value), 10, 32)
		if err != nil {
			return nil, denied("debug adapter length is invalid")
		}
		if number > maxDebugFrameBytes {
			return nil, denied("debug adapter frame size is invalid")
		}
		length = int(number)
	}
	if length < 0 {
		return nil, denied("debug adapter frame has no length header")
	}
	if length == 0 || length > maxDebugFrameBytes {
		return nil, denied("debug adapter frame size is invalid")
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(reader, body); err != nil {
		return nil, failed("debug adapter frame was truncated")
	}
	if !jsontext.Value(body).IsValid() {
		return nil, failed("debug adapter frame is not valid JSON")
	}
	return body, nil
}

// runDebug sends every request, then collects responses and events.
func runDebug(ctx, lifetime context.Context, profile *Profile, operation Operation) (Output, error) {
	if ctx.Err() != nil {
		return Output{}, ErrCancelled
	}
	if err := checkAdapter("debug", operation.Program, operation.Arguments); err != nil {
		return Output{}, err
	}
	requests := operation.Messages
	if len(requests) == 0 || len(requests) > MaxDebugRequests {
		return Output{}, denied("debug session needs 1 to 24 requests")
	}
	// Every frame is built and bounded before a process exists.
	var payload []byte
	for index, request := range requests {
		command, ok := messageText(request, "command")
		if !ok || command == "" || len(command) > 64 {
			return Output{}, denied("each debug request needs a command")
		}
		var members map[string]jsontext.Value
		if err := json.Unmarshal(request, &members); err != nil {
			return Output{}, denied("each debug request needs a command")
		}
		arguments := members["arguments"]
		if len(arguments) == 0 {
			arguments = jsontext.Value("null")
		}
		body, err := json.Marshal(map[string]any{"seq": index + 1, "type": "request", "command": command,
			"arguments": arguments}, json.Deterministic(true))
		if err != nil {
			return Output{}, failed(err.Error())
		}
		if len(body) > maxDebugFrameBytes {
			return Output{}, denied("debug request frame is too large")
		}
		payload = append(payload, "Content-Length: "+strconv.Itoa(len(body))+"\r\n\r\n"...)
		payload = append(payload, body...)
	}
	if err := checkAdapterTimeout("debug", operation.TimeoutMS); err != nil {
		return Output{}, err
	}
	return runAdapter(ctx, lifetime, profile, "debug", operation.Program, operation.Arguments, operation.TimeoutMS,
		func(stdin io.Writer, stdout *bufio.Reader) (any, error) {
			if _, err := stdin.Write(payload); err != nil {
				return nil, failed("debug adapter input closed")
			}
			responses, events := []jsontext.Value{}, []jsontext.Value{}
			total := 0
			for len(responses) < len(requests) {
				frame, err := readDebugFrame(stdout)
				if err != nil {
					return nil, err
				}
				kind, _ := messageText(frame, "type")
				switch {
				case kind == "response":
					responses = append(responses, frame)
				case kind == "event" && len(events) < maxDebugEvents:
					events = append(events, frame)
				case kind == "event":
					continue
				default:
					return nil, denied("debug adapter sent an unsupported message")
				}
				if total += len(frame); total > maxDebugSessionBytes {
					return nil, denied("debug session output is too large")
				}
			}
			return struct {
				Events    []jsontext.Value `json:"events"`
				Responses []jsontext.Value `json:"responses"`
			}{events, responses}, nil
		})
}

// validateBrowserURL allows http, https and trusted local pages without
// credentials or whitespace.
func validateBrowserURL(profile *Profile, url string) error {
	if url == "" || len(url) > 2048 || strings.ContainsFunc(url, func(r rune) bool {
		return strings.ContainsRune(" \t\n\v\f\r", r) || r == 0x85 || r == 0xa0 || r >= 0x2000 && r <= 0x200a || r == 0x1680 || r == 0x2028 || r == 0x2029 || r == 0x202f || r == 0x205f || r == 0x3000
	}) {
		return denied("browser URL must be 1 to 2048 characters without whitespace")
	}
	scheme, rest, found := strings.Cut(url, "://")
	if !found {
		return denied("browser URL needs an absolute http, https, or file scheme")
	}
	if scheme != "http" && scheme != "https" && scheme != "file" {
		return denied("browser URL scheme must be http, https, or file")
	}
	authority, _, _ := strings.Cut(rest, "/")
	if strings.ContainsAny(authority, `@\`) {
		return denied("browser URL cannot carry credentials")
	}
	if scheme != "file" {
		return nil
	}
	if !filepath.IsAbs(rest) || slices.Contains(strings.Split(rest, "/"), "..") {
		return denied("local browser page must be an absolute path under a trusted root")
	}
	resolved, err := filepath.EvalSymlinks(rest)
	if err != nil {
		return denied("local browser page does not exist")
	}
	inside := func(root string) bool {
		relative, err := filepath.Rel(root, resolved)
		return err == nil && filepath.IsLocal(relative)
	}
	if !inside(profile.Workspace) && !slices.ContainsFunc(profile.ReadOnlyRoots, inside) {
		return denied("local browser page is outside the workspace and reference roots")
	}
	return nil
}

func checkBrowserCommand(profile *Profile, command jsontext.Value) error {
	name, _ := messageText(command, "command")
	if !slices.Contains(BrowserCommands, name) {
		return denied("browser session command is not in the reviewed set")
	}
	if url, ok := messageText(command, "url"); ok {
		if err := validateBrowserURL(profile, url); err != nil {
			return err
		}
	}
	if selector, ok := messageText(command, "selector"); ok &&
		(selector == "" || len(selector) > 512 || strings.ContainsRune(selector, 0)) {
		return denied("browser selector must be 1 to 512 characters")
	}
	if text, ok := messageText(command, "text"); ok && (len(text) > MaxBrowserTextBytes || strings.ContainsRune(text, 0)) {
		return denied("browser text must not exceed 4096 characters")
	}
	return nil
}
