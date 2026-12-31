//go:build linux

package harness

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/sandbox"
)

const maxParallelBaselineBytes = 8 << 20

// ParallelWorkspace is trusted host configuration, not model-facing arguments.
// RequiredFiles contains the exact source baseline explicitly supplied by the
// caller. Preparation never reads or copies operator source files.
type ParallelWorkspace struct {
	Operator      string
	Target        string
	RequiredFiles map[string][]byte
}

// ParallelJobs uses the existing job manager inside an explicitly selected,
// isolated environment. It owns that environment only after a successful open.
// Call Shutdown before releasing the workspace. Do not copy ParallelJobs.
type ParallelJobs struct {
	*Jobs
	mu          sync.Mutex
	environment sandbox.Environment
	lock        *os.File
	jobsStopped bool
	closed      bool
}

func parallelDenied(message string) error { return errors.New("parallel workspace: " + message) }

func parallelDirectory(path string) (string, error) {
	if path == "" {
		return "", parallelDenied("an explicit existing directory is required")
	}
	absolute, err := filepath.Abs(path)
	if err != nil {
		return "", parallelDenied("the directory cannot be resolved")
	}
	resolved, err := filepath.EvalSymlinks(absolute)
	if err != nil {
		return "", parallelDenied("the directory is unavailable")
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.IsDir() {
		return "", parallelDenied("the selected path is not a directory")
	}
	return resolved, nil
}

func insideParallel(root, path string) bool {
	relative, err := filepath.Rel(root, path)
	return err == nil && (relative == "." || filepath.IsLocal(relative))
}

func parallelPreflight(ctx context.Context, workspace ParallelWorkspace, environment sandbox.Environment, stateDir string) (string, error) {
	if ctx == nil || environment == nil || stateDir == "" {
		return "", parallelDenied("context, environment, and separate state are required")
	}
	value := reflect.ValueOf(environment)
	switch value.Kind() {
	case reflect.Pointer, reflect.Map, reflect.Slice, reflect.Func, reflect.Chan, reflect.Interface:
		if value.IsNil() {
			return "", parallelDenied("an environment is required")
		}
	}
	if ctx.Err() != nil {
		return "", ctx.Err()
	}
	operator, err := parallelDirectory(workspace.Operator)
	if err != nil {
		return "", err
	}
	target, err := parallelDirectory(workspace.Target)
	if err != nil {
		return "", err
	}
	if insideParallel(target, operator) {
		return "", parallelDenied("the target cannot contain the operator workspace")
	}
	actual, err := parallelDirectory(environment.Workspace())
	if err != nil || actual != target || !environment.Isolation().Filesystem {
		return "", parallelDenied("a filesystem-isolated environment bound to the target is required")
	}
	// Resolve existing parents even if the final state directory does not exist.
	absoluteState, err := filepath.Abs(stateDir)
	if err != nil {
		return "", parallelDenied("the state directory cannot be resolved")
	}
	parent, err := filepath.EvalSymlinks(filepath.Dir(absoluteState))
	if err != nil {
		return "", parallelDenied("the state parent is unavailable")
	}
	state := filepath.Join(parent, filepath.Base(absoluteState))
	if resolved, resolveErr := filepath.EvalSymlinks(state); resolveErr == nil {
		state = resolved
	}
	if insideParallel(operator, state) && !insideParallel(target, state) {
		return "", parallelDenied("state cannot be written into the operator workspace")
	}
	output, _ := environment.CaptureDirectory()
	if output != "" {
		resolved, resolveErr := parallelDirectory(output)
		if resolveErr != nil || insideParallel(operator, resolved) && !insideParallel(target, resolved) {
			return "", parallelDenied("artifacts cannot use the operator workspace")
		}
	}
	// rev-parse is read-only. Do not inherit alternate Git roots or config
	// injection variables from the operator process.
	command := exec.CommandContext(ctx, "git", "--no-optional-locks", "-C", target, "rev-parse", "--show-toplevel")
	for _, entry := range os.Environ() {
		if !strings.HasPrefix(entry, "GIT_") {
			command.Env = append(command.Env, entry)
		}
	}
	command.Env = append(command.Env, "GIT_OPTIONAL_LOCKS=0", "GIT_TERMINAL_PROMPT=0", "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull)
	root, commandErr := command.Output()
	if commandErr != nil {
		return "", parallelDenied("the selected Git workspace is unavailable")
	}
	gitRoot, err := parallelDirectory(strings.TrimSuffix(string(root), "\n"))
	if err != nil || gitRoot != target {
		return "", parallelDenied("select a worktree or clone root, not an operator subdirectory")
	}
	if err := checkParallelBaseline(target, workspace.RequiredFiles); err != nil {
		return "", err
	}
	return target, nil
}

func checkParallelBaseline(target string, required map[string][]byte) error {
	root, err := os.OpenRoot(target)
	if err != nil {
		return parallelDenied("the source baseline cannot be opened")
	}
	defer cleanup.Close(root)
	total := 0
	for name, expected := range required {
		if !filepath.IsLocal(name) || len(expected) > maxParallelBaselineBytes-total {
			return parallelDenied("the source baseline is invalid or exceeds its limit")
		}
		total += len(expected)
		file, err := root.OpenFile(name, os.O_RDONLY|syscall.O_NONBLOCK, 0)
		if err != nil {
			return parallelDenied("a required source file is missing")
		}
		info, statErr := file.Stat()
		if statErr != nil || !info.Mode().IsRegular() || info.Size() != int64(len(expected)) {
			cleanup.Close(file)
			return parallelDenied("the selected source baseline does not match")
		}
		actual, readErr := io.ReadAll(io.LimitReader(file, int64(len(expected))+1))
		cleanup.Close(file)
		if readErr != nil || !bytes.Equal(actual, expected) {
			return parallelDenied("the selected source baseline does not match")
		}
	}
	return nil
}

func lockParallelWorkspace(target string) (*os.File, error) {
	path := filepath.Join(target, ".agent-work")
	if err := os.Mkdir(path, 0o700); err != nil && !errors.Is(err, os.ErrExist) {
		return nil, parallelDenied("the private reservation directory is unavailable")
	}
	var directory syscall.Stat_t
	if syscall.Lstat(path, &directory) != nil || directory.Mode&syscall.S_IFMT != syscall.S_IFDIR || directory.Uid != uint32(os.Geteuid()) || directory.Mode&0o777 != 0o700 {
		return nil, parallelDenied("the reservation directory must be private and owned")
	}
	fd, err := syscall.Open(path, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, parallelDenied("the private reservation directory is unavailable")
	}
	defer func() { cleanup.Report(syscall.Close(fd)) }()
	var pinned syscall.Stat_t
	if syscall.Fstat(fd, &pinned) != nil || pinned.Dev != directory.Dev || pinned.Ino != directory.Ino || pinned.Mode != directory.Mode || pinned.Uid != directory.Uid {
		return nil, parallelDenied("the private reservation directory changed")
	}
	lockFD, err := syscall.Openat(fd, "parallel-workspace.lock", syscall.O_CREAT|syscall.O_RDWR|syscall.O_NOFOLLOW|syscall.O_CLOEXEC|syscall.O_NONBLOCK, 0o600)
	if err != nil {
		return nil, parallelDenied("the reservation file is unavailable")
	}
	file := os.NewFile(uintptr(lockFD), "parallel-workspace-lock")
	var info syscall.Stat_t
	if syscall.Fstat(lockFD, &info) != nil || info.Mode&syscall.S_IFMT != syscall.S_IFREG || info.Uid != uint32(os.Geteuid()) || info.Mode&0o777 != 0o600 || info.Nlink != 1 {
		cleanup.Close(file)
		return nil, parallelDenied("the reservation file must be private, regular, and owned")
	}
	if syscall.Flock(lockFD, syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		cleanup.Close(file)
		return nil, parallelDenied("the selected workspace is busy")
	}
	// Keep the lock inode. Unlinking it would let a second owner lock a replacement.
	return file, nil
}

// OpenParallelJobs validates and reserves an already selected worktree or clone.
// It does not create a worktree, copy changes, select a backend, raise limits,
// start a service, or take environment ownership on failure.
func OpenParallelJobs(ctx context.Context, stateDir, session string, workspace ParallelWorkspace, environment sandbox.Environment) (*ParallelJobs, error) {
	target, err := parallelPreflight(ctx, workspace, environment, stateDir)
	if err != nil {
		return nil, err
	}
	lock, err := lockParallelWorkspace(target)
	if err != nil {
		return nil, err
	}
	if ctx.Err() != nil {
		cleanup.Close(lock)
		return nil, ctx.Err()
	}
	jobs, err := OpenJobs(stateDir, session, environment)
	if err != nil {
		cleanup.Close(lock)
		return nil, err
	}
	return &ParallelJobs{Jobs: jobs, environment: environment, lock: lock}, nil
}

// Shutdown retains the workspace reservation if owned-process cleanup fails.
// The caller can retry cleanup. It never stops another session's environment.
func (p *ParallelJobs) Shutdown() error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closed {
		return nil
	}
	if !p.jobsStopped {
		if err := p.Jobs.Shutdown(); err != nil {
			return err
		}
		p.jobsStopped = true
	}
	if err := p.environment.Shutdown(); err != nil {
		return err
	}
	p.closed = true
	return p.lock.Close()
}
