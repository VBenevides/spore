// Session-scoped persistent code runtimes. All execution stays in the selected sandbox.
package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"sync"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const MaxCodeWorkers = 8
const MaxCodeWorkerNameBytes = 32

func validCodeWorkerName(name string) bool {
	if name == "" || len(name) > MaxCodeWorkerNameBytes {
		return false
	}
	for _, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < '0' || b > '9') && b != '_' && b != '-' {
			return false
		}
	}
	return true
}

type codeWorkerEntry struct {
	runtime  sandbox.Runtime
	session  sandbox.CodeSession
	lifetime context.Context
	cancel   context.CancelFunc
}

// Workers starts no runtime until the first Run call.
type Workers struct {
	environment sandbox.Environment
	mu          sync.Mutex
	lifecycle   sync.Mutex
	entries     map[string]*codeWorkerEntry
}

func NewWorkers(environment sandbox.Environment) *Workers {
	return &Workers{environment: environment, entries: map[string]*codeWorkerEntry{}}
}
func (w *Workers) session(name string, runtime sandbox.Runtime) (*codeWorkerEntry, error) {
	w.lifecycle.Lock()
	defer w.lifecycle.Unlock()
	w.mu.Lock()
	if entry := w.entries[name]; entry != nil {
		w.mu.Unlock()
		if entry.runtime != runtime {
			return nil, questionDenied(fmt.Sprintf("worker %s already uses the %s runtime", name, entry.runtime))
		}
		return entry, nil
	}
	if len(w.entries) >= MaxCodeWorkers {
		w.mu.Unlock()
		return nil, questionDenied(fmt.Sprintf("at most %d code workers may be live at once", MaxCodeWorkers))
	}
	w.mu.Unlock()
	session, err := w.environment.CodeSession(runtime)
	if err != nil {
		if errors.Is(err, sandbox.ErrDenied) {
			return nil, err
		}
		return nil, &sandbox.Error{Kind: sandbox.KindFailed, Message: "code worker start failed: " + err.Error()}
	}
	lifetime, cancel := context.WithCancel(context.Background())
	entry := &codeWorkerEntry{runtime: runtime, session: session, lifetime: lifetime, cancel: cancel}
	w.mu.Lock()
	w.entries[name] = entry
	w.mu.Unlock()
	return entry, nil
}
func (w *Workers) Run(ctx context.Context, name string, runtime sandbox.Runtime, code string, timeoutMS uint64) (jsontext.Value, error) {
	if !validCodeWorkerName(name) {
		return nil, questionDenied("worker name must be 1 to 32 lowercase letters, digits, underscores, or dashes")
	}
	if _, err := sandbox.ParseRuntime(string(runtime)); err != nil {
		return nil, err
	}
	if err := sandbox.ValidateCodeTimeout(timeoutMS); err != nil {
		return nil, err
	}
	if err := sandbox.ValidateCode(code); err != nil {
		return nil, err
	}
	if ctx.Err() != nil {
		return nil, sandbox.ErrCancelled
	}
	entry, err := w.session(name, runtime)
	if err != nil {
		return nil, err
	}
	run, cancel := context.WithCancel(entry.lifetime)
	defer cancel()
	stopped := make(chan struct{})
	stop := context.AfterFunc(ctx, func() { cancel(); entry.session.Shutdown(); close(stopped) })
	defer func() {
		if !stop() {
			<-stopped
		}
	}()
	output, err := entry.session.Run(run, code, timeoutMS)
	if ctx.Err() != nil {
		return nil, sandbox.ErrCancelled
	}
	if err != nil {
		return nil, err
	}
	return mustJSON(map[string]any{"worker": name, "runtime": entry.session.Runtime(), "stdout": output.Stdout, "stderr": output.Stderr, "truncated": output.Truncated}), nil
}
func (w *Workers) Reset(name string) error {
	w.lifecycle.Lock()
	defer w.lifecycle.Unlock()
	if !validCodeWorkerName(name) {
		return questionDenied("invalid worker name")
	}
	w.mu.Lock()
	entry := w.entries[name]
	delete(w.entries, name)
	w.mu.Unlock()
	if entry != nil {
		entry.cancel()
		entry.session.Shutdown()
	}
	return nil
}
func (w *Workers) Status(name string) jsontext.Value {
	w.mu.Lock()
	defer w.mu.Unlock()
	if entry := w.entries[name]; entry != nil {
		return mustJSON(map[string]any{"worker": name, "runtime": entry.runtime, "live": true})
	}
	return mustJSON(map[string]any{"worker": name, "runtime": nil, "live": false})
}
func (w *Workers) Shutdown() {
	w.lifecycle.Lock()
	defer w.lifecycle.Unlock()
	w.mu.Lock()
	entries := w.entries
	w.entries = map[string]*codeWorkerEntry{}
	w.mu.Unlock()
	for _, entry := range entries {
		entry.cancel()
	}
	for _, entry := range entries {
		entry.session.Shutdown()
	}
}

type CodeWorker struct{ workers *Workers }

func NewCodeWorker(workers *Workers) *CodeWorker { return &CodeWorker{workers: workers} }
func (*CodeWorker) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "code_worker", Description: "Optional persistent code worker. A named runtime keeps state between calls, for example variables, functions, and the working directory. The runtime is one reviewed option, sh or python, and it runs inside the selected sandbox. Each request is bounded in code size, output size, and time. Use reset to discard state. The worker belongs to this server process.", Parameters: jsontext.Value(`{"type":"object","additionalProperties":false,"required":["action"],"properties":{"action":{"type":"string","enum":["run","reset","status"]},"worker":{"type":"string","minLength":1,"maxLength":32},"runtime":{"type":"string","enum":["sh","python"]},"code":{"type":"string","maxLength":65536},"timeout_ms":{"type":"integer","minimum":1,"maximum":60000}}}`)}
}
func (*CodeWorker) ReadOnly() bool { return false }
func (c *CodeWorker) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	args := struct {
		protocol.Closed
		Action    string `json:"action"`
		Worker    string `json:"worker" wire:"default"`
		Runtime   string `json:"runtime" wire:"default"`
		Code      string `json:"code" wire:"default"`
		TimeoutMS uint64 `json:"timeout_ms" wire:"default"`
	}{Worker: "main", Runtime: "python", TimeoutMS: 10000}
	if err := protocol.Decode(arguments, &args); err != nil {
		return "", questionDenied(err.Error())
	}
	switch args.Action {
	case "status":
		return string(c.workers.Status(args.Worker)), nil
	case "reset":
		if err := c.workers.Reset(args.Worker); err != nil {
			return "", err
		}
		return string(mustJSON(map[string]any{"worker": args.Worker, "reset": true})), nil
	case "run":
		runtime, err := sandbox.ParseRuntime(args.Runtime)
		if err != nil {
			return "", err
		}
		output, err := c.workers.Run(ctx, args.Worker, runtime, args.Code, args.TimeoutMS)
		return string(output), err
	default:
		return "", questionDenied("code worker action must be run, reset, or status")
	}
}

var _ agent.Tool = (*CodeWorker)(nil)
