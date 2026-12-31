package sandbox

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"os"
	"os/exec"
	"slices"
	"sync"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/documents"
)

// DirectBackend runs operations on the host, without isolation.
type DirectBackend struct {
	// Worker is the program that parses documents.
	Worker string
}

func (*DirectBackend) Name() string { return "none" }

// lifetime lets Shutdown cancel the running operations and wait for them.
type lifetime struct {
	mu      sync.Mutex
	context context.Context
	cancel  context.CancelFunc
	running sync.WaitGroup
}

func newLifetime() *lifetime {
	l := &lifetime{}
	l.context, l.cancel = context.WithCancel(context.Background())
	return l
}

func (l *lifetime) enter() (func(), error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.context.Err() != nil {
		return nil, denied("environment is closed")
	}
	l.running.Add(1)
	return l.running.Done, nil
}

func (l *lifetime) close() {
	l.mu.Lock()
	l.cancel()
	l.mu.Unlock()
	l.running.Wait()
}

type directEnvironment struct {
	profile     Profile
	life        *lifetime
	ledger      quotaLedger
	quota       QuotaReport
	worker      string
	documents   string // private cache directory
	integration chan struct{}
	lsp         *lspPool
}

// prepareProfile checks the environment and makes the roots real paths.
func prepareProfile(profile *Profile) error {
	if err := ValidateShellEnvironment(profile.Environment); err != nil {
		return err
	}
	if err := ValidateSharedEnvironment(profile.SharedEnvironment); err != nil {
		return err
	}
	workspace, err := canonical(profile.Workspace)
	if err != nil {
		return err
	}
	roots := slices.Clone(profile.ReadOnlyRoots)
	for i, root := range roots {
		if roots[i], err = canonical(root); err != nil {
			return err
		}
	}
	profile.Workspace, profile.ReadOnlyRoots = workspace, roots
	profile.Environment = maps.Clone(profile.Environment)
	profile.SharedEnvironment = maps.Clone(profile.SharedEnvironment)
	profile.WritableRoots = slices.Clone(profile.WritableRoots)
	return nil
}

func isDirectory(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.IsDir()
}

// Create makes a host environment.
func (b *DirectBackend) Create(_ context.Context, profile Profile) (Environment, error) {
	if err := prepareProfile(&profile); err != nil {
		return nil, err
	}
	if !isDirectory(profile.Workspace) {
		return nil, denied("workspace is not a directory")
	}
	report, err := NewQuotaReport(profile.Quota, "none", QuotaCapabilities{AggregateProcesses: true})
	if err != nil {
		return nil, denied(err.Error())
	}
	environment := &directEnvironment{profile: profile, life: newLifetime(), quota: report, worker: b.Worker,
		integration: make(chan struct{}, 1), lsp: newLSPPool()}
	if profile.DocumentCache == "" && !profile.NoDocumentCache {
		environment.documents, _ = os.MkdirTemp("", "spore-documents-")
	}
	return environment, nil
}

func (e *directEnvironment) Isolation() Isolation { return Isolation{Backend: "none"} }
func (e *directEnvironment) Workspace() string    { return e.profile.Workspace }
func (e *directEnvironment) Quota() QuotaReport   { return e.quota }

func (e *directEnvironment) CaptureDirectory() (string, string) {
	return e.profile.Scratch, e.profile.Scratch
}

func (e *directEnvironment) Shutdown() error {
	e.life.close()
	e.lsp.close()
	if e.documents != "" {
		return os.RemoveAll(e.documents)
	}
	return nil
}

func (e *directEnvironment) Execute(ctx context.Context, operation Operation) (Output, error) {
	done, err := e.life.enter()
	if err != nil {
		return Output{}, err
	}
	defer done()
	if ctx.Err() != nil {
		return Output{}, ErrCancelled
	}
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return Output{}, err
	}
	defer release()
	if operation.Kind == OpMCP || operation.Kind == OpLSP {
		select {
		case e.integration <- struct{}{}:
			defer func() { <-e.integration }()
		default:
			if operation.Kind == OpMCP {
				return Output{}, denied("process integration is busy")
			}
			return Output{}, denied("language server is busy")
		}
	}
	switch operation.Kind {
	case OpMCP:
		return runMCP(ctx, e.life.context, &e.profile, operation)
	case OpLSP:
		return runLSP(ctx, e.life.context, &e.profile, operation, e.lsp)
	case OpRead:
		return e.read(ctx, operation)
	case OpDebug:
		return runDebug(ctx, e.life.context, &e.profile, operation)
	case OpInspect:
		return inspect(ctx, e.life.context, &e.profile, operation)
	case OpShell:
		return shell(ctx, e.life.context, &e.profile, operation.Command, operation.TimeoutMS, false, "")
	case OpManagedShell:
		return shell(ctx, e.life.context, &e.profile, operation.Command, operation.TimeoutMS, true, operation.Live)
	case OpSearch:
		return runSearch(&e.profile, operation, stopped(ctx, e.life.context))
	case OpASTSearch:
		return astSearch(&e.profile, astRequest{Path: operation.Path, Pattern: operation.Pattern, Language: operation.Language, Limit: operation.Limit}, ctx, e.life.context)
	case OpVerifiedEditFiles:
		return editFiles(&e.profile, operation.Files, stopped(ctx, e.life.context))
	}
	return fileOperation(&e.profile, operation)
}

func (e *directEnvironment) read(ctx context.Context, operation Operation) (Output, error) {
	read, err := readFile(&e.profile, operation.Path, operation.Offset, operation.Limit)
	switch {
	case err != nil:
		return Output{}, ioFailure(err)
	case read.directory != nil:
		return *read.directory, nil
	case read.text != nil:
		return Output{Stdout: read.text.body(), Truncated: read.text.cut}, nil
	}
	defer cleanup.Close(read.document.file)
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	defer context.AfterFunc(e.life.context, cancel)()
	release, err := documents.Acquire(ctx)
	if err != nil {
		return Output{}, documentError(err)
	}
	defer release()
	data, err := read.document.finish()
	if err != nil {
		return Output{}, err
	}
	command := func(ctx context.Context, arguments []string) (*exec.Cmd, error) {
		return exec.CommandContext(ctx, e.worker, arguments...), nil
	}
	request := documents.Request{Data: data, Path: operation.Path, Offset: operation.Offset, Limit: operation.Limit}
	cache := e.profile.DocumentCache
	if cache == "" {
		cache = e.documents
	}
	var output documents.Output
	if cache == "" || e.profile.NoDocumentCache {
		output, err = documents.Run(ctx, command, request)
	} else {
		output, err = documents.RunCached(ctx, command, request, cache)
	}
	if err != nil {
		return Output{}, documentError(err)
	}
	return Output{Stdout: output.Stdout, Truncated: output.Truncated}, nil
}

func documentError(err error) error {
	if errors.Is(err, documents.ErrCancelled) {
		return ErrCancelled
	}
	return failed(fmt.Sprint(err))
}

// CodeSession starts a persistent worker on the host.
func (e *directEnvironment) CodeSession(runtime Runtime) (CodeSession, error) {
	done, err := e.life.enter()
	if err != nil {
		return nil, err
	}
	defer done()
	if !e.profile.AllowUnsandboxed {
		return nil, denied("code workers need a sandbox, and the none backend has no isolation")
	}
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return nil, err
	}
	command := exec.Command(runtime.program(), runtime.launchArguments()...)
	command.Dir = e.profile.Workspace
	command.Env = []string{}
	for _, environment := range []map[string]string{e.profile.Environment, e.profile.SharedEnvironment} {
		for _, key := range slices.Sorted(maps.Keys(environment)) {
			command.Env = append(command.Env, key+"="+environment[key])
		}
	}
	return startCodeSession(e.life.context, runtime, command, release)
}
