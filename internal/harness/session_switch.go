package harness

// Session changes of a live application: new, resume, soft delete, branch and
// tree. Each one needs an idle application.

import (
	"encoding/json/jsontext"
	"errors"
	"os"
	"path/filepath"
	"slices"

	"github.com/VBenevides/spore/internal/policy"
)

// BackendChanges reports whether id stores another sandbox backend, which
// needs a reopened application.
func (a *Application) BackendChanges(id *string) bool {
	a.mu.RLock()
	defer a.mu.RUnlock()
	wanted := a.config.Backend
	if id != nil {
		if stored := SessionBackend(a.config.StateDir, *id); stored != "" {
			wanted = stored
		}
	}
	return wanted != a.backendName
}

// SwitchSession resumes id, or starts a new session when id is nil. A failure
// leaves the current session active.
func (a *Application) SwitchSession(id *string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.switchSessionLocked(id)
}

func (a *Application) switchSessionLocked(id *string) (err error) {
	if a.reservedTurn != "" {
		return errors.New("wait for the active turn before switching sessions")
	}
	if id != nil && *id == a.sessionID && !trashContains(a.config.StateDir, a.sessionID) {
		return nil
	}
	var selected string
	var session *Session
	if id != nil {
		if session, err = existingSession(a.config.StateDir, *id); err != nil {
			return err
		}
		selected = *id
	} else if selected, session, err = CreateNamedSession(filepath.Join(a.config.StateDir, SessionsDirectory)); err != nil {
		return err
	}
	adopted := false
	defer func() {
		if adopted {
			return
		}
		_ = session.Close()
		// A failed switch must not leave the reserved file in the list.
		if id == nil {
			_ = os.Remove(SessionPath(a.config.StateDir, selected))
		}
	}()
	if session.RecordCount() == 0 {
		if err := session.Append(mustJSON(map[string]any{
			"type": "session", "workspace": a.config.Workspace, "page_context_version": 1,
			"agent_backend": NativeManifest(&a.config),
		})); err != nil {
			return err
		}
	}
	header, _ := parseObject(session.Records()[0])
	if workspace, _ := objectString(header, "workspace"); workspace != a.config.Workspace {
		return errors.New("session belongs to another workspace")
	}
	history, err := session.History()
	if err != nil {
		return err
	}
	// Validate the destination route before changing the active session.
	base := a.config
	base.Mode = a.defaultMode
	config, err := sessionConfig(&base, session.Records())
	if err != nil {
		return err
	}
	restoreSessionYolo(&config, selected)
	if id == nil && config.Script == nil {
		a.configureNewSessionRoute(&config)
	}
	// Slots edited since this journal last ran take effect on switching to it.
	followed := id != nil && !base.DefaultModelOverride && followDefaultRoutes(&config)
	config.ResolveReasoning()
	filter := secretFilter(&config)
	provider, fallbackUsed, fallbackRoutes, err := providerBundle(&config, filter)
	if err != nil {
		return err
	}
	if config.Script == nil && config.Provider != nil && (id == nil || followed) {
		if err := session.Append(mustJSON(map[string]any{
			"type": "model", "provider": *config.Provider, "model": config.ModelID(),
			"thinking": config.ReasoningEffort, "pinned": false,
		})); err != nil {
			return err
		}
	}
	if err := a.selectSessionTools(selected); err != nil {
		return err
	}
	adopted = true
	previous := a.session
	a.session, a.sessionID, a.config = session, selected, config
	a.replaceHistoryLocked(history)
	a.secrets, a.provider, a.fallbackUsed, a.fallbackRoutes = filter, provider, fallbackUsed, fallbackRoutes
	a.context = ConfiguredContextManager(&config, provider)
	if a.delegation != nil {
		a.delegation.SetProvider(provider)
	}
	live := config
	a.agent.SetProvider(provider, NativeContext(&live, provider, a.context))
	// Leaving a YOLO session must restore the selected approval policy.
	effective := a.approvalMode
	if a.readOnlyHost {
		effective = policy.ApprovalStrict
	}
	a.guard.SetApprovalPolicy(effective)
	a.agent.SetPolicy(a.toolPolicyFor(&a.config, a.guard))
	err = previous.Close()
	// One journal can hold a large part of the resident set.
	ReleaseFreeMemory()
	return err
}

func existingSession(stateDir, id string) (*Session, error) {
	if !validSessionIdentity(id) {
		return nil, errors.New("invalid session identifier")
	}
	if trashContains(stateDir, id) {
		return nil, errors.New("session is in trash; restore it with /session trash")
	}
	path := SessionPath(stateDir, id)
	if info, err := os.Stat(path); err != nil || !info.Mode().IsRegular() {
		return nil, errors.New("session does not exist")
	}
	return OpenSessionActive(path)
}

func (a *Application) configureNewSessionRoute(config *Config) {
	defaults := a.config.EffectiveDefaultModels()
	routes := defaults.Routes()
	var chosen *DefaultModel
	for _, route := range routes {
		if routeAvailable(route.Route.Provider, config.StateDir) {
			chosen = route.Route
			break
		}
	}
	if chosen == nil && len(routes) > 0 {
		chosen = routes[0].Route
	}
	if chosen != nil {
		kind, model := chosen.Provider, chosen.Model
		config.Provider, config.Model, config.ReasoningEffort = &kind, &model, chosen.Thinking
		config.DefaultModelOverride = false
	}
	config.Endpoint = nil
	if config.Provider != nil && a.primaryProvider != nil && *config.Provider == *a.primaryProvider {
		config.Endpoint = a.primaryEndpoint
	}
}

// selectSessionTools moves the session-owned stores, or moves them all back.
func (a *Application) selectSessionTools(selected string) error {
	var moves []func(string) error
	if a.delegation != nil {
		moves = append(moves, a.delegation.SelectSession)
	}
	if a.jobs != nil {
		moves = append(moves, a.jobs.Select)
	}
	if a.tasks != nil {
		moves = append(moves, a.tasks.Select)
	}
	moves = append(moves, a.questions.Select, a.approvals.Select)
	for index, move := range moves {
		if err := move(selected); err != nil {
			for _, undo := range slices.Backward(moves[:index]) {
				_ = undo(a.sessionID)
			}
			return err
		}
	}
	if a.workers != nil {
		a.workers.Shutdown()
	}
	// Another session must not see the tabs and cookies of this one.
	if a.browserUse != nil {
		a.browserUse.Reset()
	}
	if a.computer != nil {
		a.computer.Reset()
	}
	a.agent.ResetToolSession()
	return nil
}

// DeleteSession moves the active session to the trash and starts a new one, or
// trashes another idle session.
func (a *Application) DeleteSession(target string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.readOnlyHost {
		return errors.New("read-only host inspection does not allow session deletion")
	}
	if target != a.sessionID {
		return DeleteIdleSession(&a.config, target)
	}
	if err := markTrash(a.config.StateDir, target); err != nil {
		return err
	}
	if err := a.switchSessionLocked(nil); err != nil {
		return errors.Join(err, unmarkTrash(a.config.StateDir, target))
	}
	return nil
}

// BranchSession forks the active session before page and switches to the fork.
func (a *Application) BranchSession(page uint64, label *string) (Fork, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.reservedTurn != "" {
		return Fork{}, errors.New("cancel or finish the active turn before branching")
	}
	// A stub never reaches a branch: the fork copies the original records.
	records, err := a.session.FullRecords()
	if err != nil {
		return Fork{}, err
	}
	fork, err := ForkRecords(a.config.StateDir, a.sessionID, records, page, label)
	if err != nil {
		return Fork{}, err
	}
	return fork, a.switchSessionLocked(&fork.Session)
}

// SessionTree reads the bounded tree from disk, so a running turn keeps the
// journal lock.
func SessionTree(stateDir, session string, running bool) (jsontext.Value, error) {
	records, _, err := ReadLiveLite(stateDir, session)
	if err != nil {
		return nil, errors.New("the session could not be read: " + err.Error())
	}
	return BranchTree(stateDir, session, records, running)
}
