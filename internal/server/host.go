package server

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"sync"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

const maxExecs = 8

// hostTasks are commands and installations that run beside turns.
type hostTasks struct {
	ctx    context.Context
	cancel context.CancelFunc
	// execEvents carries exec events. A nil event ends one command.
	execEvents chan protocol.EventKind
	execs      int
	installed  chan installation
	installs   map[string]pendingInstall
	provision  bool
	// install is replaced by tests.
	install func(ctx context.Context, name, workspace string) error

	usageMu sync.Mutex
	// usageWaiting holds the requests that share the running quota lookup.
	usageWaiting []string
}

// lookupUsage answers every request that waits while one lookup runs.
func (s *Server) lookupUsage(id string) {
	s.host.usageMu.Lock()
	s.host.usageWaiting = append(s.host.usageWaiting, id)
	first := len(s.host.usageWaiting) == 1
	s.host.usageMu.Unlock()
	if !first {
		return
	}
	state, ctx := s.stateDir(), s.host.ctx
	s.lookups.Add(1)
	go func() {
		defer s.lookups.Done()
		accounts, err := func() (accounts []protocol.UsageAccount, err error) {
			defer func() {
				if recover() != nil {
					err = errors.New("task panicked")
				}
			}()
			return harness.AccountUsage(ctx, state)
		}()
		s.host.usageMu.Lock()
		waiting := s.host.usageWaiting
		s.host.usageWaiting = nil
		s.host.usageMu.Unlock()
		for _, id := range waiting {
			// A stalled consumer is detected by the request loop's own writes.
			if err != nil {
				_ = s.sendError(&id, -32000, err.Error())
			} else {
				_ = s.sendResult(id, map[string]any{"accounts": accounts})
			}
		}
	}()
}

type pendingInstall struct {
	cancel  context.CancelFunc
	request string // empty for a startup installation
}

type installation struct {
	name string
	err  error
}

// ProvisionExtensions installs enabled and missing extensions at startup. Only
// the executable host asks for it.
func (s *Server) ProvisionExtensions() { s.host.provision = true }

func (s *Server) startHost(ctx context.Context) {
	h := &s.host
	h.ctx, h.cancel = context.WithCancel(ctx)
	h.execEvents = make(chan protocol.EventKind, 64)
	h.installed = make(chan installation, len(protocol.ExtensionNames))
	h.installs = map[string]pendingInstall{}
	if !h.provision || s.app == nil {
		return
	}
	config := s.app.Config()
	if installAllowed(&config) != nil {
		return
	}
	for _, name := range protocol.ExtensionNames {
		if config.Extensions.Enabled(name) && !harness.ExtensionInstalled(name, config.Workspace) {
			s.startInstall(name, config.Workspace, "")
		}
	}
}

// stopHost cancels the tasks and waits until they stop using the session.
func (s *Server) stopHost() {
	h := &s.host
	h.cancel()
	for h.execs > 0 {
		if <-h.execEvents == nil {
			h.execs--
		}
	}
	for range h.installs {
		<-h.installed
	}
	h.installs = nil
}

func (s *Server) forwardExec(event protocol.EventKind) error {
	if event == nil {
		s.host.execs--
		return nil
	}
	return s.emitCore(nil, event)
}

func installAllowed(config *harness.Config) error {
	switch {
	case config.ReadOnlyHost || config.Mode != policy.ModeExec:
		return errors.New("extension installation requires a writable EXEC session")
	case !config.WebNetwork:
		return errors.New("extension installation is disabled because web network access is off")
	case config.Script != nil:
		return errors.New("scripted sessions do not install extensions")
	}
	return nil
}

// installProgress tells the client how far an installation that it asked for
// is. A full output queue drops the step, so a download never waits for it.
func (s *Server) installProgress(name string, progress harness.InstallProgress) {
	data, err := protocol.Encode(map[string]any{"jsonrpc": "2.0", "method": "install_progress",
		"params": map[string]any{"name": name, "stage": progress.Stage, "done": progress.Done, "total": progress.Total}})
	if err != nil {
		return
	}
	select {
	case s.out <- outFrame{data: append(data, '\n')}:
	default:
	}
}

func (s *Server) startInstall(name, workspace, request string) {
	ctx, cancel := context.WithCancel(s.host.ctx)
	s.host.installs[name] = pendingInstall{cancel, request}
	if request != "" {
		ctx = harness.WithInstallProgress(ctx, func(progress harness.InstallProgress) { s.installProgress(name, progress) })
	}
	install, done := s.host.install, s.host.installed
	if install == nil {
		install = harness.InstallExtension
	}
	go func() {
		result := installation{name: name, err: errors.New("installation worker failed")}
		defer func() {
			_ = recover()
			done <- result
		}()
		result.err = install(ctx, name, workspace)
		if errors.Is(ctx.Err(), context.Canceled) && result.err != nil {
			result.err = errors.New("installation cancelled")
		}
	}()
}

func (s *Server) finishInstall(done installation) error {
	pending := s.host.installs[done.name]
	delete(s.host.installs, done.name)
	pending.cancel()
	message := done.name + " installed. Add ~/.local/bin to PATH if needed. Tool permissions are unchanged."
	if done.name == "browser" && done.err == nil && s.app != nil {
		message = "Browser extension installed. Enable the browser_use tool to use it."
		if config := s.app.Config(); slices.Contains(config.EffectiveTools(), "browser_use") {
			// The restart registers the tool.
			message = "Browser extension installed. Spore restarts when idle to add browser_use."
			s.queueRestartKey("extensions.browser")
		}
	}
	if done.err != nil {
		message = fmt.Sprintf("%s installation failed: %v", done.name, done.err)
	}
	if pending.request == "" {
		return s.emitCore(nil, protocol.NoticeEvent{Message: message})
	}
	if done.err != nil {
		return s.sendError(&pending.request, -32000, message)
	}
	snapshot, err := s.app.SettingsSnapshot()
	if err != nil {
		return s.sendError(&pending.request, -32000, err.Error())
	}
	data, err := protocol.Encode(snapshot)
	if err != nil {
		return err
	}
	reply := map[string]any{}
	if err := protocol.Decode(data, &reply); err != nil {
		return err
	}
	reply["message"] = message
	return s.sendResult(pending.request, reply)
}

// emitExtensionGuidance tells the user how to get an enabled tool that needs a
// missing extension.
func (s *Server) emitExtensionGuidance() error {
	if s.app == nil {
		return nil
	}
	config := s.app.Config()
	if message := harness.BrowserGuidance(&config); message != "" {
		return s.emitCore(nil, protocol.NoticeEvent{Message: message})
	}
	return nil
}

// cancelDisabledInstalls stops installations that a settings change forbids.
func (s *Server) cancelDisabledInstalls(update protocol.SettingsUpdate) {
	value := func(key string) string { return string(update.Changes[key]) }
	for name, pending := range s.host.installs {
		if value("mode") == `"plan"` || value("web_network") == "false" ||
			pending.request == "" && value("extensions."+name) == "false" {
			pending.cancel()
		}
	}
}

// handleHost serves usage, exec and extension installation.
func (s *Server) handleHost(id string, command protocol.Command) (bool, error) {
	switch c := command.(type) {
	case protocol.UsageCommand:
		s.lookupUsage(id)
		return true, nil
	case protocol.ExecCommand:
		if s.host.execs >= maxExecs {
			return true, errors.New("at most eight exec commands can run at once")
		}
		exec := "exec-" + id
		if err := s.sendResult(id, map[string]any{"accepted": true, "exec_id": exec}); err != nil {
			return true, err
		}
		s.host.execs++
		runner, events, ctx := s.app.ExecAgent(), s.host.execEvents, s.host.ctx
		go func() {
			defer func() {
				_ = recover()
				events <- nil
			}()
			// The outcome reaches the client as an exec_finished event.
			_, _ = harness.RunExec(ctx, exec, runner, c.Command, events)
		}()
		return true, nil
	case protocol.InstallExtensionCommand:
		config := s.app.Config()
		if !slices.Contains(protocol.ExtensionNames, c.Name) {
			return true, errors.New("unknown extension")
		}
		if err := installAllowed(&config); err != nil {
			return true, err
		}
		if _, running := s.host.installs[c.Name]; running {
			return true, fmt.Errorf("%s installation is already in progress", c.Name)
		}
		s.startInstall(c.Name, config.Workspace, id)
		return true, nil
	}
	return false, nil
}
