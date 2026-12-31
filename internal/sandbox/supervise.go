package sandbox

import (
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	cancelGrace    = 5 * time.Second
	collectTimeout = 2 * time.Second
	streamCeiling  = 8 << 20
	deadlineReason = "command deadline exceeded"
)

// privateDirectory makes a directory for this user only, below base when base
// is not empty.
func privateDirectory(base, prefix string) (string, error) {
	if base != "" {
		if err := os.MkdirAll(base, 0o700); err != nil {
			return "", err
		}
	}
	return os.MkdirTemp(base, prefix)
}

type captureMode struct {
	job, headTail, shellOutput bool
}

type captured struct {
	text      string
	truncated bool
	err       error
}

// capture reads one stream to the log file and keeps the visible part.
func capture(reader io.Reader, log *os.File, stop func(), limit int, mode captureMode) captured {
	var shell *headTail
	if mode.headTail {
		shell = newHeadTail(limit)
	}
	var foreground *shellPreview
	if mode.shellOutput {
		foreground = newShellPreview(limit)
	}
	var visible []byte
	total := 0
	buffer := make([]byte, 8192)
	for {
		count, readErr := reader.Read(buffer)
		if count > 0 {
			chunk, start := buffer[:count], total
			total += count
			if !mode.shellOutput && total > streamCeiling {
				stop()
				if !mode.job {
					return captured{err: failed("command output exceeds 8 MiB per stream")}
				}
				if shell != nil {
					text, _ := shell.finish(start)
					return captured{text: text, truncated: true}
				}
				return captured{text: lossyUTF8(visible), truncated: true}
			}
			if _, err := log.Write(chunk); err != nil {
				stop()
				return captured{err: err}
			}
			switch {
			case mode.shellOutput:
				foreground.push(chunk)
			case shell != nil:
				shell.push(chunk, start)
			default:
				visible = append(visible, chunk[:min(count, max(limit-len(visible), 0))]...)
			}
		}
		if readErr == io.EOF {
			break
		}
		if readErr != nil {
			return captured{err: readErr}
		}
	}
	switch {
	case mode.shellOutput:
		text, truncated := foreground.finish(total)
		return captured{text: text, truncated: truncated}
	case shell != nil:
		text, truncated := shell.finish(total)
		return captured{text: text, truncated: truncated}
	}
	return captured{text: lossyUTF8(visible), truncated: total > len(visible)}
}

type supervision struct {
	timeoutMS    uint64
	visibleLimit int
	limits       Limits
	job          bool // report an error as an exit code
	headTail     bool
	shellOutput  bool
	ceilingJob   bool
	live         string // path prefix for the files of a managed job
	captureRoot  string
}

func livePath(live, stream string) string {
	if live == "" {
		return ""
	}
	return live + "." + stream
}

func launchFailure(command *exec.Cmd, err error) error {
	program := command.Path
	if len(command.Args) > 0 {
		program = command.Args[0]
	}
	missingDirectory := false
	if command.Dir != "" {
		info, statErr := os.Stat(command.Dir)
		missingDirectory = statErr != nil || !info.IsDir()
	}
	var cause string
	switch {
	case missingDirectory && (errors.Is(err, fs.ErrNotExist) || errors.Is(err, syscall.ENOTDIR)):
		cause = fmt.Sprintf("the working directory %s does not exist", command.Dir)
	case errors.Is(err, fs.ErrNotExist) || errors.Is(err, exec.ErrNotFound):
		cause = fmt.Sprintf("the program %s was not found", program)
	case errors.Is(err, fs.ErrPermission):
		cause = fmt.Sprintf("the program %s cannot run: permission denied", program)
	default:
		// The error of Go can name the path, but no argument or value.
		cause = fmt.Sprintf("the program %s did not start: %v", program, err)
	}
	return failed("command did not start: " + cause)
}

// start runs the command in its own group with the limits applied. A limit
// that cannot apply stops the start.
func start(command *exec.Cmd, limits Limits) (*cgroup, error) {
	group, err := limits.prepare()
	if err != nil {
		return nil, err
	}
	cpus, err := limits.cpus()
	if err != nil {
		group.close()
		return nil, err
	}
	command.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if group != nil {
		directory, err := os.Open(group.path)
		if err != nil {
			group.close()
			return nil, failed("memory limit cannot be enforced here: " + err.Error())
		}
		defer cleanup.Close(directory)
		command.SysProcAttr.UseCgroupFD = true
		command.SysProcAttr.CgroupFD = int(directory.Fd())
	}
	if cpus != nil {
		err = startPinned(command, cpus)
	} else {
		err = command.Start()
	}
	if err != nil {
		group.close()
		if _, ok := errors.AsType[*Error](err); ok {
			return nil, err
		}
		return nil, launchFailure(command, err)
	}
	return group, nil
}

func exitCode(state *os.ProcessState) int {
	if status, ok := state.Sys().(syscall.WaitStatus); ok && status.Signaled() {
		return 128 + int(status.Signal())
	}
	return state.ExitCode()
}

func lastBytes(text string, limit int) string {
	start := max(len(text)-limit, 0)
	for start < len(text) && text[start]&0xc0 == 0x80 {
		start++
	}
	return text[start:]
}

// supervise runs one command until it ends, the deadline passes, or a context
// is done. It owns the standard streams and the process group of the command.
// The lifetime context is the life of the environment.
func supervise(ctx, lifetime context.Context, command *exec.Cmd, options supervision) (Output, error) {
	ceiling := uint64(MaxCommandTimeoutMS)
	switch {
	case options.ceilingJob:
		ceiling = MaxShellTimeoutMS + 4000
	case options.job:
		ceiling = 86_400_000
	case options.shellOutput:
		ceiling = MaxShellTimeoutMS
	}
	noDeadline := options.timeoutMS == 0 && (options.ceilingJob || options.job || options.shellOutput)
	if !noDeadline && (options.timeoutMS < 1 || options.timeoutMS > ceiling) {
		return Output{}, denied(fmt.Sprintf("timeout must be 1..%d milliseconds", ceiling))
	}
	if options.timeoutMS > uint64(math.MaxInt64/int64(time.Millisecond)) {
		return Output{}, denied("timeout overflows a duration")
	}
	if ctx.Err() != nil || lifetime.Err() != nil {
		if !options.job {
			return Output{}, ErrCancelled
		}
		return Output{Stderr: "\n" + ErrCancelled.Error(), ExitCode: 130}, nil
	}
	logs, err := privateDirectory(options.captureRoot, "spore-output-")
	if err != nil {
		return Output{}, err
	}
	keepLogs := false
	defer func() {
		if !keepLogs {
			cleanup.RemoveAll(logs)
		}
	}()

	var readers, files [2]*os.File
	var writers [2]*os.File
	defer func() {
		for _, file := range []*os.File{readers[0], readers[1], writers[0], writers[1], files[0], files[1]} {
			if file != nil {
				cleanup.Close(file)
			}
		}
	}()
	for i, name := range []string{"stdout", "stderr"} {
		path := livePath(options.live, name)
		if path == "" {
			path = filepath.Join(logs, name)
		}
		if files[i], err = os.Create(path); err != nil {
			return Output{}, err
		}
		if readers[i], writers[i], err = os.Pipe(); err != nil {
			return Output{}, err
		}
	}
	command.Stdin = nil
	command.Stdout, command.Stderr = writers[0], writers[1]
	group, err := start(command, options.limits)
	if err != nil {
		return Output{}, err
	}
	defer group.close()
	cleanup.Close(writers[0])
	cleanup.Close(writers[1])
	pid := command.Process.Pid
	exited := make(chan error, 1)
	go func() { exited <- command.Wait() }()
	unwatch, err := watch(pid)
	if err != nil {
		cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
		cleanup.Report(<-exited)
		return Output{}, err
	}
	defer unwatch()
	// This runs on each path, so no member of the group stays.
	defer func() { cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL)) }()

	if path := livePath(options.live, "pid"); path != "" {
		cleanup.Report(os.WriteFile(path, []byte(strconv.Itoa(pid)), 0o666))
		if ticks, ok := GroupStartTicks(pid); ok {
			cleanup.Report(os.WriteFile(livePath(options.live, "start"), []byte(strconv.FormatUint(ticks, 10)), 0o666))
		}
	}
	mode := captureMode{options.job, options.headTail, options.shellOutput}
	overflow := make(chan struct{}, 2)
	var streams [2]chan captured
	for i := range streams {
		streams[i] = make(chan captured, 1)
		go func() {
			streams[i] <- capture(readers[i], files[i], func() { overflow <- struct{}{} }, options.visibleLimit, mode)
		}()
	}

	var deadline <-chan time.Time
	if !noDeadline {
		timer := time.NewTimer(time.Duration(options.timeoutMS) * time.Millisecond)
		defer timer.Stop()
		deadline = timer.C
	}
	var stopped error
	graceful, reaped := false, false
	select {
	case <-ctx.Done():
		stopped, graceful = ErrCancelled, true
	case <-lifetime.Done():
		stopped, graceful = ErrCancelled, true
	case <-overflow:
		stopped = failed("output capture limit exceeded")
	case <-deadline:
		stopped, graceful = failed(deadlineReason), true
	case err := <-exited:
		reaped = true
		if _, isExit := errors.AsType[*exec.ExitError](err); err != nil && !isExit {
			stopped = err
		}
	}
	if stopped != nil && !reaped {
		if graceful {
			if path := livePath(options.live, "ports"); path != "" {
				if ports := GroupListeners(pid); len(ports) > 0 {
					text := make([]string, len(ports))
					for i, port := range ports {
						text[i] = strconv.Itoa(int(port))
					}
					cleanup.Report(os.WriteFile(path, []byte(strings.Join(text, ",")), 0o666))
				}
			}
			cleanup.Report(syscall.Kill(-pid, syscall.SIGTERM))
			select {
			case err := <-exited:
				cleanup.Report(err)
				reaped = true
			case <-time.After(cancelGrace):
			}
		}
		if !reaped {
			cleanup.Report(command.Process.Kill())
			cleanup.Report(<-exited)
		}
	}
	cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))

	var results [2]captured
	collect := time.NewTimer(collectTimeout)
	defer collect.Stop()
	for i := range streams {
		select {
		case results[i] = <-streams[i]:
		case <-collect.C:
			// A process that left the group holds the pipe open.
			return Output{}, failed("output collection deadline exceeded")
		}
		if results[i].err != nil {
			return Output{}, results[i].err
		}
	}
	out, errOut := results[0], results[1]
	result := Output{Stdout: out.text, Stderr: errOut.text, Truncated: out.truncated || errOut.truncated}
	switch {
	case stopped == nil:
		result.ExitCode = exitCode(command.ProcessState)
	case options.job:
		result.ExitCode = 124
		if errors.Is(stopped, ErrCancelled) {
			result.ExitCode = 130
		}
		result.Stderr += "\n" + stopped.Error()
	case graceful && !errors.Is(stopped, ErrCancelled):
		keepLogs = true
		return Output{}, failed(fmt.Sprintf(
			"command deadline exceeded; process group terminated; command was not retried\nFull output: %s (private directory; retained until removed)\nPartial stdout (last 8192 bytes):\n%s\nPartial stderr (last 8192 bytes):\n%s\nInspect partial results before deciding whether to rerun. Use managed jobs for potentially long checks.",
			logs, lastBytes(out.text, 8192), lastBytes(errOut.text, 8192)))
	default:
		return Output{}, stopped
	}
	if result.Truncated && !options.job {
		keepLogs = true
		result.Stderr += fmt.Sprintf("\nFull output: %s (private directory; retained until removed)", logs)
	}
	return result, nil
}
