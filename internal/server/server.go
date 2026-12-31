package server

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/harness/secrets"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const outputTimeout = 5 * time.Second

// Application is the host surface used by the request loop.
type Application interface {
	Snapshot() map[string]any
	BeginTurn() (string, error)
	RunPrompt(ctx context.Context, text string, events chan<- agent.Event) (string, error)
	SaveSettings(protocol.SettingsUpdate) (uint64, error)
	ApplySavedSettings(protocol.SettingsUpdate) error
	SetModeLive(string) error
	SetApprovalPolicyLive(string) (bool, error)
	Close() error
	SessionID() string
	Approvals() *harness.Approvals
	Agent() *agent.Agent
	Config() harness.Config
	CurrentModelID() string
	BackendStatus() (running, next, configured string)
	SetSandbox(backend string) (func() error, error)
	SetDelegation(enabled bool) error
	SetFallback(route *string) error
	MemoryStats() (map[string]any, error)
	SetFavorite(update protocol.FavoriteUpdate) (map[string]any, error)
	Secrets() *secrets.Filter
	SelectModel(provider, model string) error
	SetThinking(effort *string) error
	AddModel(provider, model string) error
	RemoveModel(provider, model string) error
	LogoutAccount(provider, id string) error
	UseEndpoint(kind models.Kind, endpoint, model string) error
	ExecAgent() *agent.Agent
	BackendChanges(id *string) bool
	SwitchSession(id *string) error
	DeleteSession(target string) error
	BranchSession(page uint64, label *string) (harness.Fork, error)
	Jobs() *harness.Jobs
	Tasks() *harness.Tasks
	Questions() *harness.Questions
	AnswerQuestion(protocol.QuestionAnswer) error
	SettingsSnapshot() (protocol.SettingsSnapshot, error)
	ApplySettings(protocol.SettingsUpdate) (uint64, error)
	SetMode(string) error
	SetApprovalPolicy(*string) error
	SetYolo(*bool) error
	PrepareRoute() []string
	RunRequest(context.Context, string, chan<- agent.Event) error
	RunBtw(context.Context, string, chan<- agent.Event) error
	SeedContext([]models.Message) error
	CompactionJob() (*harness.CompactionJob, error)
	CommitCompaction(harness.CompactionReport) (harness.CompactionOutcome, error)
	ActiveAccountID() string
	AdmitPrompt(text string, attachments []string) (string, error)
	StartupSteps() []harness.StartupStep
	ReasoningLevels() []string
	WithdrawLastPrompt() (uint64, error)
	SetADHD(bool) error
	SaveControl(key string, value any) error
	SaveFallback(route *string) error
}

// Server is the JSON-RPC loop around one live application.
type Server struct {
	app         Application
	snapshot    map[string]any
	out         chan outFrame
	stopOut     chan struct{}
	abort       chan struct{}
	sequence    atomic.Uint64
	initial     bool
	running     bool
	turnID      string
	next        continuation
	agents      agentState
	deferred    []func() error
	selections  []protocol.Command // held for the next prompt
	lookups     sync.WaitGroup     // replies built outside the request loop
	lookupSlots chan struct{}
	reopen      Reopen
	watched     watches

	pendingDelegation *bool // queued during a turn
	reload            Reload
	login             loginState
	host              hostTasks
	deviceFlow        func(models.Kind) (models.DeviceFlow, error) // nil uses the provider
	restartKeys       []string                                     // saved changes that need a new application
	restartSaved      map[string]jsontext.Value                    // saved values that replace launch flags
	history           harness.HistoryReader
	cancel            context.CancelCauseFunc // of the running turn
	compacting        bool
	compaction        *compaction
	side              sideState
	proxy             *ProxyController
	proxyStops        atomic.Int32
	started           time.Time
	lastTrim          atomic.Uint64 // of the trim after a history read
}

// NewServer creates a server loop for app.
func NewServer(app Application) *Server {
	s := &Server{app: app, lookupSlots: make(chan struct{}, maxLookups), started: time.Now()}
	s.history.Loaded = s.loadedRecords
	s.snapshot = s.initialSnapshot()
	return s
}

// initialSnapshot adds the startup timings and the accounts.
func (s *Server) initialSnapshot() map[string]any {
	started := time.Now()
	snapshot := s.app.Snapshot()
	steps := append(s.app.StartupSteps(), harness.StartupStep{
		Phase: "Initial server snapshot", Milliseconds: uint64(time.Since(started).Milliseconds()),
	})
	snapshot["startup_steps"] = steps
	state, _ := snapshot["state_dir"].(string)
	if accounts, err := harness.ListAccountSummaries(state, nil); err == nil {
		snapshot["accounts"] = accounts
	}
	return snapshot
}

// SetProxy attaches the API proxy controller.
func (s *Server) SetProxy(proxy *ProxyController) { s.proxy = proxy }

type promptDone struct {
	text      string
	err       error
	cancelled bool
}

type readResult struct {
	frame []byte
	err   error
}

// Serve runs the request loop until shutdown, EOF or an output failure.
func (s *Server) Serve(ctx context.Context, input io.Reader, output io.Writer) error {
	s.out = make(chan outFrame, 256)
	s.stopOut = make(chan struct{})
	s.abort = make(chan struct{})
	writerErr := make(chan error, 1)
	var writerWG sync.WaitGroup
	writerWG.Add(1)
	// A session switch replaces the application, but the workspace stays.
	mask := redactor{}
	if s.app != nil {
		mask.filter = s.app.Secrets()
	}
	go func() {
		defer writerWG.Done()
		write := func(frame outFrame) bool {
			defer protocol.Trace(protocol.TraceProtocol)()
			shown, err := mask.display(frame)
			if err == nil {
				_, err = output.Write(shown)
			}
			if err != nil {
				writerErr <- err
				return false
			}
			return true
		}
		for {
			select {
			case frame := <-s.out:
				if !write(frame) {
					return
				}
			case <-s.stopOut:
				// Replies queued before the stop, such as the shutdown
				// acknowledgment, still go out.
				for {
					select {
					case frame := <-s.out:
						if !write(frame) {
							return
						}
					default:
						return
					}
				}
			}
		}
	}()
	var serveErr error
	defer func() {
		s.lookups.Wait()
		close(s.stopOut)
		if !errors.Is(serveErr, errConsumerStalled) {
			writerWG.Wait()
		}
	}()
	go func() {
		select {
		case <-ctx.Done():
			close(s.abort)
		case <-s.stopOut:
		}
	}()
	reads := make(chan readResult, 1)
	reader := bufio.NewReader(input)
	go func() {
		for {
			frame, err := protocol.ReadFrame(reader)
			reads <- readResult{frame, err}
			if err != nil {
				return
			}
		}
	}()
	var events chan agent.Event
	var finished chan promptDone
	ids := protocol.NewRequestIDs(4096)
	s.watch()
	defer s.unwatch()
	s.startHost(ctx)
	agentTicker := time.NewTicker(time.Second)
	defer agentTicker.Stop()
	defer s.stopCompaction()
	defer s.stopSide()
	var timer sandbox.LoopTimer
	defer func() {
		if report, on := sandbox.TimingReport(); on {
			fmt.Fprintln(os.Stderr, report)
		}
	}()
loop:
	for {
		timer.Finish()
		if err := s.finishCompactionIfReady(); err != nil {
			serveErr = err
			break loop
		}
		if err := s.restartIfDue(); err != nil {
			serveErr = err
			break loop
		}
		select {
		case <-ctx.Done():
			timer.Wake()
			serveErr = ctx.Err()
			break loop
		case err := <-writerErr:
			timer.Wake()
			serveErr = err
			break loop
		case result := <-reads:
			timer.Wake()
			if result.err != nil {
				if errors.Is(result.err, io.EOF) {
					break loop
				}
				_ = s.sendError(nil, -32700, result.err.Error())
				break loop
			}
			request, err := protocol.DecodeRequest(result.frame)
			if err != nil {
				_ = s.sendError(nil, -32600, err.Error())
				continue
			}
			if err := ids.Reserve(request.ID); err != nil {
				_ = s.sendError(&request.ID, -32600, err.Error())
				continue
			}
			if !s.initial && request.Command.Method() != "initialize" {
				_ = s.sendError(&request.ID, -32000, "initialize first")
				continue
			}
			shutdown, err := s.handle(ctx, request.ID, request.Command, &events, &finished)
			if err != nil {
				if errors.Is(err, errSessionLost) {
					_ = s.sendError(&request.ID, -32000, err.Error())
					serveErr = err
					break loop
				}
				if errors.Is(err, errConsumerStalled) {
					serveErr = err
					break loop
				}
				if sendErr := s.sendError(&request.ID, -32000, err.Error()); sendErr != nil {
					serveErr = sendErr
					break loop
				}
			}
			if shutdown {
				break loop
			}
		case event, ok := <-events:
			timer.Wake()
			if !ok {
				events = nil
				continue
			}
			for event != nil {
				var next agent.Event
				event, next = mergeDeltas(event, events)
				// The session is idle before the client sees the terminal event,
				// so its next request is not refused.
				if _, terminal := event.(protocol.TurnFinishedEvent); terminal {
					if err := s.finishTurn(ctx, &events, &finished, event, nil); err != nil {
						serveErr = err
						break loop
					}
				} else if err := s.emitTurn(event); err != nil {
					serveErr = err
					break loop
				}
				event = next
			}
		case state, ok := <-s.watched.questions:
			timer.Wake()
			if !ok {
				s.watched.questions = nil
			} else if s.initial {
				if err := s.emitCore(nil, protocol.QuestionStateEvent{SessionID: state.SessionID, Question: state.Question}); err != nil {
					serveErr = err
					break loop
				}
			}
		case board, ok := <-s.watched.tasks:
			timer.Wake()
			if !ok {
				s.watched.tasks = nil
			} else if s.initial {
				if err := s.emitCore(nil, protocol.TasksStateEvent{Board: board}); err != nil {
					serveErr = err
					break loop
				}
			}
		case _, ok := <-s.watched.jobs:
			timer.Wake()
			if !ok {
				s.watched.jobs = nil
			} else if s.initial {
				if err := s.emitJobs(!s.running); err != nil {
					serveErr = err
					break loop
				}
			}
		case update := <-s.watched.jobUpdate:
			timer.Wake()
			if err := s.finishJobs(update); err != nil {
				serveErr = err
				break loop
			}
		case event, ok := <-s.compactionEvents():
			timer.Wake()
			if !ok {
				s.compaction.events = nil
			} else if err := s.forwardCompaction(event); err != nil {
				serveErr = err
				break loop
			}
		case report := <-s.compactionDone():
			timer.Wake()
			if err := s.receiveReport(report); err != nil {
				serveErr = err
				break loop
			}
		case event, ok := <-s.side.events:
			timer.Wake()
			if !ok {
				s.side.events = nil
			} else if err := s.forwardSide(event); err != nil {
				serveErr = err
				break loop
			}
		case failure := <-s.side.done:
			timer.Wake()
			if err := s.finishSide(failure); err != nil {
				serveErr = err
				break loop
			}
		case event := <-s.host.execEvents:
			timer.Wake()
			if err := s.forwardExec(event); err != nil {
				serveErr = err
				break loop
			}
		case done := <-s.host.installed:
			timer.Wake()
			if err := s.finishInstall(done); err != nil {
				serveErr = err
				break loop
			}
		case result := <-s.authDone():
			timer.Wake()
			if err := s.finishAuth(ctx, result); err != nil {
				serveErr = err
				break loop
			}
		case callback, open := <-s.callbacks():
			timer.Wake()
			if err := s.finishCallback(ctx, callback, open); err != nil {
				serveErr = err
				break loop
			}
		case <-s.watched.models:
			timer.Wake()
			if err := s.refreshReasoningLevels(); err != nil {
				serveErr = err
				break loop
			}
		case <-s.agentPoll(agentTicker):
			timer.Wake()
			if err := s.pollAgents(); err != nil {
				serveErr = err
				break loop
			}
		case <-s.idleGoal():
			timer.Wake()
			if err := s.continueIdleGoal(ctx, &events, &finished); err != nil {
				serveErr = err
				break loop
			}
		case result := <-finished:
			timer.Wake()
			if err := s.finishTurn(ctx, &events, &finished, nil, &result); err != nil {
				serveErr = err
				break loop
			}
		}
	}
	reason := "spore-server stopped"
	if serveErr != nil {
		reason = "spore-server error: " + serveErr.Error()
	}
	s.cancelActive(reason)
	s.cancelLogin()
	s.stopHost()
	if finished != nil {
		// The turn still uses the session. Wait for it before closing.
		if events != nil {
			for range events {
			}
		}
		<-finished
	}
	if s.proxy != nil {
		s.proxy.Stop()
	}
	if s.app != nil {
		_ = s.app.Close()
	}
	return serveErr
}

// cancelActive stops the running turn and side question. Their errors and the
// tool results name the reason.
func (s *Server) cancelActive(reason string) {
	sandbox.SetCancelReason(reason)
	cause := errors.New(reason)
	if s.cancel != nil {
		s.cancel(cause)
	}
	if s.sideRunning() {
		s.side.cancel(cause)
	}
}

var errConsumerStalled = errors.New("protocol consumer stalled")

func (s *Server) send(data []byte) error { return s.enqueue(outFrame{data: data}) }

func (s *Server) enqueue(frame outFrame) error {
	timer := time.NewTimer(outputTimeout)
	defer timer.Stop()
	select {
	case s.out <- frame:
		return nil
	case <-timer.C:
		return errConsumerStalled
	case <-s.abort:
		return errConsumerStalled
	}
}

func (s *Server) sendResult(id string, value any) error {
	frame, err := protocol.Result(id, value)
	if err != nil {
		return err
	}
	return s.send(append(frame, '\n'))
}

func (s *Server) sendError(id *string, code int, message string) error {
	frame, err := protocol.ErrorResponse(id, code, message)
	if err != nil {
		return err
	}
	return s.send(append(frame, '\n'))
}

func (s *Server) nextSequence() uint64 { return s.sequence.Add(1) }

func (s *Server) emitCore(turn *string, kind protocol.EventKind) error {
	s.track(kind)
	return s.notify(turn, kind)
}

// notify sends an event that does not describe the main session.
func (s *Server) notify(turn *string, kind protocol.EventKind) error {
	defer protocol.Trace(protocol.TraceProtocol)()
	event := protocol.Event{Sequence: s.nextSequence(), TurnID: turn, Kind: kind}
	frame, err := protocol.Notification(event)
	if err != nil {
		return err
	}
	return s.send(append(frame, '\n'))
}

// track keeps the cached snapshot current during a turn, when the application
// cannot be read.
func (s *Server) track(kind protocol.EventKind) {
	values := map[string]any{}
	switch event := kind.(type) {
	case protocol.PageStateEvent:
		values["page"], values["page_count"] = event.Page, event.Total
	case protocol.ContextArchivedEvent:
		values["archived_through"] = event.Through
	case protocol.ContextSizeEvent:
		values["context_used"], values["context_estimated"] = event.Tokens, true
	default:
		return
	}
	// A queued reply can still hold the earlier map.
	next := maps.Clone(s.snapshot)
	if next == nil {
		next = map[string]any{}
	}
	maps.Copy(next, values)
	s.snapshot = next
}

func (s *Server) emitTurn(kind agent.Event) error {
	turn := s.turnID
	return s.emitCore(&turn, forwardAgentEvent(kind))
}

func (s *Server) startPrompt(ctx context.Context, id, text string, attachments []string, events *chan agent.Event, finished *chan promptDone) error {
	if s.app == nil {
		return errors.New("application unavailable")
	}
	if text == "" || len(text) > 262_144 {
		return errors.New("invalid prompt text")
	}
	if err := s.applySelections(); err != nil {
		return err
	}
	notice, err := s.app.AdmitPrompt(text, attachments)
	if notice != "" {
		if err := s.emitCore(nil, protocol.NoticeEvent{Message: notice}); err != nil {
			return err
		}
	}
	if err != nil {
		return err
	}
	err = s.startTurn(ctx, id, false, events, finished, func(run context.Context, ch chan agent.Event) (string, error) {
		return s.app.RunPrompt(run, text, ch)
	})
	if err == nil {
		s.next.withdrawable, s.next.account, s.next.continued = true, s.next.turnAccount, nil
	}
	return err
}

// startTurn runs a task that owns the main session until it reports.
func (s *Server) startTurn(ctx context.Context, id string, detached bool, events *chan agent.Event, finished *chan promptDone, task func(context.Context, chan agent.Event) (string, error)) error {
	defer protocol.Trace(protocol.TraceTurnSetup)()
	// The route changes before the turn, so the footer names the right one.
	notices := s.app.PrepareRoute()
	turnID, err := s.app.BeginTurn()
	if err != nil {
		return err
	}
	if len(notices) > 0 {
		s.snapshot = s.app.Snapshot()
	}
	s.running = true
	s.next.withdrawable, s.next.withdraw, s.next.started = false, false, time.Now()
	s.next.turnAccount = s.app.ActiveAccountID()
	s.turnID = turnID
	sandbox.ClearCancelReason()
	runCtx, cancel := context.WithCancelCause(ctx)
	s.cancel = cancel
	ch := make(chan agent.Event, 64)
	*events = ch
	done := make(chan promptDone, 1)
	*finished = done
	accepted := map[string]any{"accepted": true, "turn_id": turnID}
	if detached {
		accepted["detached"] = true
	}
	if id != "" {
		err = s.sendResult(id, accepted)
	}
	for _, notice := range notices {
		if err == nil {
			err = s.emitCore(nil, protocol.NoticeEvent{Message: notice})
		}
	}
	if len(notices) > 0 && err == nil {
		err = s.emitState()
	}
	if err != nil {
		cancel(err)
		s.running = false
		s.cancel = nil
		return err
	}
	go func() {
		defer close(ch)
		defer endStartGCTarget()
		var result promptDone
		func() {
			defer func() {
				if recover() != nil {
					result.err = errors.New("task panicked")
					// The client waits for this event.
					select {
					case ch <- protocol.TurnFinishedEvent{Status: "failed", Text: panicNotice}:
					case <-time.After(time.Second):
					}
				}
			}()
			result.text, result.err = task(runCtx, ch)
		}()
		result.cancelled = runCtx.Err() != nil
		done <- result
		cancel(nil)
	}()
	return nil
}

const panicNotice = "The task stopped unexpectedly; the session was kept. Continue or retry the request."

func (s *Server) emitState() error {
	data, err := protocol.Encode(s.snapshot)
	if err != nil {
		return err
	}
	return s.emitCore(nil, protocol.StateEvent{Snapshot: protocol.SnapshotFromJSON(data)})
}

// updateSnapshot reads session state, which a running turn owns.
func (s *Server) updateSnapshot() {
	if s.app != nil && !s.running {
		s.snapshot = s.app.Snapshot()
	}
}

func (s *Server) handle(ctx context.Context, id string, command protocol.Command, events *chan agent.Event, finished *chan promptDone) (bool, error) {
	if err := s.loginBlocks(command.Method()); err != nil {
		return false, err
	}
	if c, ok := command.(protocol.ApplySettingsCommand); ok && s.proxy != nil {
		for key := range c.Update.Changes {
			if slices.Contains(protocol.ProxyKeys, key) && s.proxy.Enabled() {
				return false, errProxyEdits
			}
		}
	}
	if s.compaction != nil {
		if handled, err := s.handleDuringCompaction(id, command); handled {
			return false, err
		}
	}
	if handled, err := s.queueSelection(id, command); handled {
		return false, err
	}
	if s.running {
		if handled, err := s.handleDuringTurn(id, command); handled {
			return false, err
		}
	}
	switch c := command.(type) {
	case protocol.InitializeCommand:
		if s.initial {
			return false, errors.New("already initialized")
		}
		s.initial = true
		if err := s.sendResult(id, map[string]any{
			"version": protocol.Version,
			"capabilities": []string{
				"prompt", "btw", "request", "exec", "cancel", "compact", "state",
				"sessions", "models", "accounts", "login", "settings", "api_proxy",
				"jobs", "questions", "tasks", "steer", "storage",
			},
			"state": s.snapshot,
		}); err != nil {
			return false, err
		}
		if err := s.emitStores(); err != nil {
			return false, err
		}
		return false, s.emitExtensionGuidance()
	case protocol.StateCommand:
		state := make(map[string]any, len(s.snapshot)+2)
		for key, value := range s.snapshot {
			state[key] = value
		}
		if s.running {
			state["active_turn"] = s.turnID
		} else {
			state["active_turn"] = nil
		}
		state["compacting"] = s.compacting
		return false, s.sendResult(id, state)
	case protocol.ShutdownCommand:
		return true, s.sendResult(id, map[string]any{"shutdown": true})
	case protocol.CancelCommand:
		requested := s.running || s.compaction != nil || s.login.auth != nil
		hadTurn := s.running || s.sideRunning()
		if s.running {
			s.next.withdraw = s.next.withdrawable && time.Since(s.next.started) <= promptWithdrawWindow
		}
		if s.compaction != nil {
			s.compaction.cancel()
		}
		s.cancelActive("User Cancelled")
		s.cancelLogin()
		if hadTurn {
			if err := s.stopJobs(); err != nil {
				return false, err
			}
		}
		return false, s.sendResult(id, map[string]any{"requested": requested})
	case protocol.BtwCommand:
		return false, s.startBtw(ctx, id, c)
	case protocol.RequestCommand:
		if s.running {
			return false, errors.New("wait for the active turn before creating a request")
		}
		return false, s.startTurn(ctx, id, true, events, finished, func(run context.Context, ch chan agent.Event) (string, error) {
			return "", s.app.RunRequest(run, c.Text, ch)
		})
	case protocol.CompactCommand:
		return false, s.startCompaction(ctx, id)
	case protocol.PromptCommand:
		if s.running {
			return false, errors.New("a turn is active; cancel or wait")
		}
		return false, s.startPrompt(ctx, id, c.Text, c.Attachments, events, finished)
	case protocol.ApproveToolCommand:
		if s.app == nil {
			return false, errors.New("application unavailable")
		}
		if err := s.app.Approvals().AnswerRemember(c.Session, c.ID, c.Digest, c.Allow, c.Remember); err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"answered": true, "single_use": !c.Remember, "remembered": c.Allow && c.Remember})
	case protocol.SteerCommand:
		if s.app == nil || !s.running || c.TurnID != s.turnID || c.Session != s.sessionID() {
			return false, errors.New("steering requires the current active session and turn")
		}
		applied, err := s.app.Agent().Steering().Queue(c.TurnID, agent.SteeringInput{ID: c.ID, Text: c.Text})
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"id": c.ID, "queued": !applied, "applied": applied})
	case protocol.APIProxyCommand:
		if s.proxy == nil {
			return false, errors.New("API proxy unavailable")
		}
		switch c.Action.Action {
		case "enable":
			if s.isReadOnly() {
				return false, errors.New("read-only inspection does not allow starting the proxy")
			}
			if s.proxyStops.Load() > 0 {
				return false, errors.New("the API proxy is stopping")
			}
		case "disable":
			// The running proxy can take seconds to stop.
			s.proxyStops.Add(1)
			proxy := s.proxy
			s.offload(id, func() (any, error) {
				defer s.proxyStops.Add(-1)
				return proxy.Execute(c.Action)
			})
			return false, nil
		}
		result, err := s.proxy.Execute(c.Action)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, result)
	case protocol.GetSettingsCommand:
		// The snapshot runs git, which can be slow.
		app, proxy := s.app, s.proxy
		s.offload(id, func() (any, error) {
			snapshot, err := app.SettingsSnapshot()
			if err != nil {
				return nil, err
			}
			if proxy != nil {
				proxy.Annotate(&snapshot)
			}
			return snapshot, nil
		})
		return false, nil
	case protocol.ApplySettingsCommand:
		if _, err := s.app.ApplySettings(c.Update); err != nil {
			return false, err
		}
		s.queueRestart(c.Update)
		s.cancelDisabledInstalls(c.Update)
		s.updateSnapshot()
		if err := s.emitState(); err != nil {
			return false, err
		}
		saved, err := s.settingsSnapshot()
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, saved)
	case protocol.SetModeCommand:
		if err := s.app.SetMode(c.Mode); err != nil {
			return false, err
		}
		s.updateSnapshot()
		_ = s.emitState()
		return false, s.sendResult(id, map[string]any{"mode": s.snapshot["mode"]})
	case protocol.SetApprovalPolicyCommand:
		if c.Mode == nil {
			return false, s.sendResult(id, map[string]any{"approval_policy": s.snapshot["approval_policy"]})
		}
		if err := s.app.SetApprovalPolicy(c.Mode); err != nil {
			return false, err
		}
		s.updateSnapshot()
		_ = s.emitState()
		return false, s.sendResult(id, map[string]any{"approval_policy": s.snapshot["approval_policy"]})
	case protocol.SetYoloCommand:
		if err := s.app.SetYolo(c.On); err != nil {
			return false, err
		}
		s.updateSnapshot()
		_ = s.emitState()
		return false, s.sendResult(id, map[string]any{"yolo": s.snapshot["yolo"]})
	case protocol.SetAdhdCommand:
		if err := s.app.SetADHD(c.Enabled); err != nil {
			return false, err
		}
		s.updateSnapshot()
		return false, s.sendResult(id, s.snapshot)
	case protocol.ReadTasksCommand:
		tasks := s.app.Tasks()
		if tasks == nil {
			return false, errors.New("task tracking is not enabled")
		}
		board, err := tasks.Read(c.Session)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, board)
	case protocol.UpdateTasksCommand:
		tasks := s.app.Tasks()
		if tasks == nil {
			return false, errors.New("task tracking is not enabled")
		}
		board, err := tasks.Update(c.TaskUpdate)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, board)
	case protocol.AnswerQuestionCommand:
		if err := s.app.AnswerQuestion(c.QuestionAnswer); err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"answered": true})
	case protocol.JobsCommand:
		jobs := s.app.Jobs()
		if jobs == nil {
			return false, errors.New("managed jobs are not enabled for this launch")
		}
		listed, err := jobs.List(c.Session)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"session_id": c.Session, "jobs": listed})
	case protocol.ListJobsCommand:
		listed, err := harness.ListSavedJobs(s.stateDir(), c.Session)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"jobs": listed})
	case protocol.JobCancelCommand:
		jobs := s.app.Jobs()
		if jobs == nil {
			return false, errors.New("managed jobs are not enabled for this launch")
		}
		job, err := jobs.Cancel(c.Session, c.ID)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"job": job})
	case protocol.JobOutputCommand:
		if jobs := s.app.Jobs(); jobs != nil && c.Session == s.sessionID() {
			result, err := jobs.Output(c.Session, c.ID)
			if err != nil {
				return false, err
			}
			return false, s.sendResult(id, result)
		}
		saved, err := harness.SavedJobOutput(s.stateDir(), c.Session, c.ID)
		if errors.Is(err, fs.ErrNotExist) {
			return false, errors.New("job not found")
		}
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, saved)
	case protocol.GoalStatusCommand, protocol.GoalSetCommand, protocol.GoalClearCommand, protocol.GoalListCommand, protocol.GoalSaveCommand, protocol.GoalSelectCommand, protocol.GoalUpdateCommand, protocol.GoalDeleteCommand, protocol.GoalPauseCommand:
		result, err := s.handleGoal(c)
		if err != nil {
			return false, err
		}
		if err := s.sendResult(id, result); err != nil {
			return false, err
		}
		if _, paused := c.(protocol.GoalPauseCommand); paused {
			return false, s.emitCore(nil, protocol.NoticeEvent{Message: "Goal paused; no further turn starts until /goal resume."})
		}
		return false, nil
	case protocol.GoalResumeCommand:
		return false, s.resumeGoal(ctx, id, c, events, finished)
	case protocol.ListAgentsCommand:
		listed, err := harness.ListDelegation(s.stateDir(), c.Session)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"agents": listed})
	case protocol.AgentDetailCommand:
		summary, transcript, err := harness.DelegationDetail(s.stateDir(), c.Session, c.Agent)
		if err != nil {
			return false, err
		}
		return false, s.sendResult(id, map[string]any{"agent": summary, "transcript": transcript})
	default:
		for _, handler := range []func(string, protocol.Command) (bool, error){s.handleSession, s.handleModels, s.handleHistory, s.handleControls, s.handlePermissions,
			func(id string, command protocol.Command) (bool, error) { return s.handleLogin(ctx, id, command) }, s.handleHost} {
			if handled, err := handler(id, command); handled {
				return false, err
			}
		}
		return false, fmt.Errorf("%s is not implemented", command.Method())
	}
}
