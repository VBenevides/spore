package harness

// Application orchestration: one session, its sandbox, tools, provider,
// authorization and durable stores. The server and maintenance commands share
// this host boundary.

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	hostsource "github.com/VBenevides/spore/internal"
	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness/secrets"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/tools"
)

// Application is the Go host of one live session.
type Application struct {
	mu sync.RWMutex

	config            Config
	session           *Session
	sessionID         string
	autoResumed       bool
	agent             *agent.Agent
	provider          models.Provider
	context           *ContextManager
	startup           []StartupStep
	environment       sandbox.Environment
	backend           sandbox.Backend
	secrets           *secrets.Filter
	guard             *policy.Guard
	approvals         *Approvals
	jobs              *Jobs
	tasks             *Tasks
	jobBudget         *atomic.Uint64
	questions         *Questions
	workers           *Workers
	browserUse        *BrowserUse
	computer          *ComputerUse
	delegation        *DelegationPool
	modules           *Modules
	tools             []agent.Tool
	skills            []SkillSummary
	history           []models.Message
	historyGeneration uint64
	snapshotCache     snapshotMetadataCache
	projectSnapshot   string
	approvalMode      policy.ApprovalMode
	readOnlyHost      bool
	readOnlyReason    *string
	primaryProvider   *models.Kind
	primaryModel      *string
	primaryEndpoint   *string
	fallbackUsed      *atomic.Uint64
	fallbackRoutes    []DefaultModel
	pendingImages     []models.ImagePart
	attachments       *AttachmentCache
	turnOverride      string
	reservedTurn      string // non-empty while a turn is active
	// imagesNoticeSent limits the notice about omitted images.
	imagesNoticeSent bool
	processQuota     uint32
	warm             warmup
	defaultMode      policy.Mode // launch mode, restored on a session switch
	backendName      string      // backend of the live environment
	recordsRSS       uint64      // resident bytes gained by loading the session
}

func validSessionIdentity(id string) bool {
	if id == "" || len(id) > 80 {
		return false
	}
	for _, b := range []byte(id) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '-' && b != '_' {
			return false
		}
	}
	return true
}

func routeAvailable(kind models.Kind, stateDir string) bool {
	environment, present := os.LookupEnv(kind.APIKeyVariable())
	var value *string
	if present {
		value = &environment
	}
	if !DiscoveryConfigured(kind, stateDir, value) {
		return false
	}
	snapshot, err := CredentialStore(stateDir).Snapshot()
	if err != nil {
		return true
	}
	return snapshot.HasQuota(kind.CredentialID(), models.Now())
}

func selectRoute(config *Config) (*models.Kind, *string, *string) {
	defaults := config.EffectiveDefaultModels()
	if config.DefaultModels == nil {
		copied := defaults
		config.LaunchDefaultModels = &copied
	}
	var first *DefaultModel
	if !config.DefaultModelOverride {
		if routes := defaults.Routes(); len(routes) > 0 {
			first = routes[0].Route
		}
	}
	var primaryProvider *models.Kind
	if first != nil {
		kind := first.Provider
		primaryProvider = &kind
	} else if config.Provider != nil {
		kind := *config.Provider
		primaryProvider = &kind
	}
	var primaryModel *string
	if first != nil {
		model := first.Model
		primaryModel = &model
	} else if config.Provider != nil {
		model := config.ModelID()
		primaryModel = &model
	}
	var primaryEndpoint *string
	if primaryProvider != nil {
		if _, compatible := primaryProvider.Endpoint(); compatible {
			if endpoint := config.EndpointFor(*primaryProvider); endpoint != nil {
				value := *endpoint
				primaryEndpoint = &value
			}
		} else if config.Provider != nil && *config.Provider == *primaryProvider && config.Endpoint != nil {
			value := *config.Endpoint
			primaryEndpoint = &value
		}
	}
	if pinned := config.PinnedModel; pinned != nil {
		if config.Provider == nil || *config.Provider != pinned.Provider {
			config.Endpoint = nil
		}
		kind, model := pinned.Provider, pinned.Model
		config.Provider, config.Model = &kind, &model
	}
	if config.Script == nil && !config.DefaultModelOverride && config.PinnedModel == nil {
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
			materialize := config.DefaultModels != nil || config.Model != nil ||
				config.Provider == nil || *config.Provider != chosen.Provider || config.ModelID() != chosen.Model
			if config.Provider == nil || *config.Provider != chosen.Provider {
				config.Endpoint = nil
			}
			kind := chosen.Provider
			config.Provider = &kind
			if materialize {
				model := chosen.Model
				config.Model = &model
			}
			config.ReasoningEffort = chosen.Thinking
		} else if config.DefaultModels != nil {
			config.Provider, config.Model, config.ReasoningEffort = nil, nil, nil
		}
	}
	config.ResolveReasoning()
	return primaryProvider, primaryModel, primaryEndpoint
}

func sessionConfig(config *Config, records []jsontext.Value) (Config, error) {
	next := *config
	if config.Script != nil {
		return next, nil
	}
	next.Provider, next.Model, next.PinnedModel, next.ReasoningEffort = nil, nil, nil, nil
	next.DefaultModelOverride = true
	for _, record := range records {
		kind := recordKind(record)
		if kind != "model" && kind != "mode" && kind != "thinking" {
			continue
		}
		object, ok := parseObject(record)
		if !ok {
			continue
		}
		switch kind {
		case "model":
			if raw, present := object["provider"]; present && raw.Kind() != 'n' {
				var name string
				if json.Unmarshal(raw, &name) != nil {
					return Config{}, errors.New("invalid session provider")
				}
				provider, ok := ParseProviderName(name)
				if !ok {
					return Config{}, errors.New("invalid session provider")
				}
				next.Provider = &provider
			}
			if raw, present := object["model"]; present && raw.Kind() != 'n' {
				var model string
				if json.Unmarshal(raw, &model) != nil {
					return Config{}, errors.New("invalid session model")
				}
				next.Model = &model
			}
			if raw, present := object["thinking"]; present && raw.Kind() != 'n' {
				var effort models.ReasoningEffort
				if json.Unmarshal(raw, &effort) != nil {
					return Config{}, errors.New("invalid session thinking level")
				}
				next.ReasoningEffort = &effort
			}
			pinned := true
			if raw, present := object["pinned"]; present && raw.Kind() == 'f' {
				pinned = false
			}
			next.PinnedModel = nil
			if pinned && next.Provider != nil && next.Model != nil {
				next.PinnedModel = &RoleRoute{Provider: *next.Provider, Model: *next.Model}
			}
			next.DefaultModelOverride = next.Provider == nil
		case "mode":
			if !next.ReadOnlyHost {
				raw, ok := objectString(object, "mode")
				mode, valid := policy.ParseMode(raw)
				if !ok || !valid {
					return Config{}, errors.New("invalid session mode")
				}
				next.Mode = mode
			}
		case "thinking":
			if raw, present := object["effort"]; present && raw.Kind() != 'n' {
				var effort models.ReasoningEffort
				if json.Unmarshal(raw, &effort) != nil {
					return Config{}, errors.New("invalid session thinking level")
				}
				next.ReasoningEffort = &effort
			} else if !present || raw.Kind() == 'n' {
				next.ReasoningEffort = nil
			}
		}
	}
	if config.Provider == nil || next.Provider == nil || *next.Provider != *config.Provider {
		if next.Provider != nil {
			next.Endpoint = compatibleEndpoint(config, *next.Provider)
		}
	}
	if next.Model != nil && (*next.Model == "" || len(*next.Model) > 256) {
		return Config{}, errors.New("invalid session model")
	}
	return next, nil
}

func followDefaultRoutes(config *Config) bool {
	if config.Script != nil || config.PinnedModel != nil || config.Provider == nil {
		return false
	}
	current := *config.Provider
	defaults := config.EffectiveDefaultModels()
	routes := defaults.Routes()
	named := false
	for _, route := range routes {
		if route.Route.Provider == current && route.Route.Model == config.ModelID() {
			named = true
			break
		}
	}
	if named {
		return false
	}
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
	if chosen == nil {
		return false
	}
	if config.Provider == nil || *config.Provider != chosen.Provider {
		config.Endpoint = compatibleEndpoint(config, chosen.Provider)
	}
	kind := chosen.Provider
	model := chosen.Model
	config.Provider, config.Model, config.ReasoningEffort = &kind, &model, chosen.Thinking
	return true
}

func applyPinnedModel(launch *Config, resumed *Config, session *Session) error {
	pinned := launch.PinnedModel
	if pinned == nil {
		return nil
	}
	same := resumed.Provider != nil && *resumed.Provider == pinned.Provider &&
		resumed.Model != nil && *resumed.Model == pinned.Model
	samePinned := resumed.PinnedModel != nil && *resumed.PinnedModel == *pinned
	if launch.Script != nil || samePinned && same {
		return nil
	}
	if resumed.Provider == nil || *resumed.Provider != pinned.Provider {
		resumed.Endpoint = nil
		if launch.Provider != nil && *launch.Provider == pinned.Provider {
			resumed.Endpoint = launch.Endpoint
		}
	}
	kind, model := pinned.Provider, pinned.Model
	resumed.Provider, resumed.Model, resumed.PinnedModel = &kind, &model, pinned
	resumed.ReasoningEffort = launch.ReasoningEffort
	resumed.ResolveReasoning()
	return session.Append(mustJSON(map[string]any{
		"type": "model", "provider": kind, "model": resumed.ModelID(), "thinking": resumed.ReasoningEffort, "pinned": true,
	}))
}

func initializeSession(config Config, session *Session) (Config, error) {
	if session.RecordCount() != 0 {
		resumed, err := sessionConfig(&config, session.Records())
		if err != nil {
			return Config{}, err
		}
		if err := applyPinnedModel(&config, &resumed, session); err != nil {
			return Config{}, err
		}
		resumed.ResolveReasoning()
		if !config.DefaultModelOverride && followDefaultRoutes(&resumed) {
			resumed.ResolveReasoning()
			var provider any
			if resumed.Provider != nil {
				provider = *resumed.Provider
			}
			if err := session.Append(mustJSON(map[string]any{
				"type": "model", "provider": provider, "model": resumed.ModelID(),
				"thinking": resumed.ReasoningEffort, "pinned": false,
			})); err != nil {
				return Config{}, err
			}
		}
		return resumed, nil
	}
	if err := session.Append(mustJSON(map[string]any{
		"type": "session", "workspace": config.Workspace, "page_context_version": 1,
		"agent_backend": NativeManifest(&config),
	})); err != nil {
		return Config{}, err
	}
	if config.Script == nil && config.Provider != nil {
		if err := session.Append(mustJSON(map[string]any{
			"type": "model", "provider": *config.Provider, "model": config.ModelID(),
			"thinking": config.ReasoningEffort, "pinned": config.PinnedModel != nil,
		})); err != nil {
			return Config{}, err
		}
	}
	return config, nil
}

// stopModulesAfterError stops the activated modules and keeps both causes.
func stopModulesAfterError(modules *Modules, cause error) error {
	if err := modules.Shutdown(); err != nil {
		return fmt.Errorf("%w; module cleanup also failed: %w", cause, err)
	}
	return cause
}

func applicationProfile(config *Config, session string) sandbox.Profile {
	backend := config.Backend
	if session != "" {
		if stored := SessionBackend(config.StateDir, session); stored != "" {
			backend = stored
		}
	}
	profile := sandbox.Profile{
		Workspace: config.Workspace, ReadOnlyRoots: append([]string{}, config.ReadOnlyRoots...),
		WritableRoots: config.AllWritableRoots(), InheritEnvironment: backend == "none" && !config.CleanEnvironment,
		HostPaths: backend == "none" && !config.ReadOnlyHost, Network: config.SandboxNetwork,
		Quota: config.Quota, ScratchLimitMB: config.SandboxScratchMB,
		SharedEnvironment: config.SharedEnvironment, DownloadDir: config.DownloadDir(),
		DenyHome: os.Getenv("HOME"),
	}
	if backend == "none" {
		profile.Environment = map[string]string{}
		for key, value := range config.ShellEnvironment {
			profile.Environment[key] = value
		}
		profile.AllowUnsandboxed = true
		if config.ShellHome != nil {
			profile.Home = *config.ShellHome
		}
	} else {
		profile.Environment = map[string]string{}
	}
	for _, pair := range ResolveGitIdentity(config.Workspace, config.Git).Environment() {
		profile.Environment[pair[0]] = pair[1]
	}
	if backend == "bubblewrap" && config.SandboxReadOnlyHome {
		profile.ReadOnlyHome = true
	}
	if session != "" {
		profile.Scratch = filepath.Join(ShellDir(config.StateDir), session)
	}
	if backend == "bubblewrap" && config.SandboxSSHAgent && !config.ReadOnlyHost {
		profile.SSHAgent = os.Getenv("SSH_AUTH_SOCK")
	}
	limits := sandbox.LimitsFromSettings(config.SandboxCPUCores, config.SandboxMemoryMB)
	selection, err := config.CPUSelection()
	if err != nil {
		selection = []uint16{}
	}
	limits.CPUList = selection
	profile.Limits = limits
	paths, _ := config.DenyPaths()
	profile.DenyPaths = &paths
	return profile
}

func buildApplicationBackend(config *Config, worker, backend string) (sandbox.Backend, error) {
	if backend == "docker" || backend == "podman" {
		if config.ContainerImage == nil {
			return nil, errors.New("container image is required")
		}
		instance := sandbox.NewBubblewrapBackend(worker)
		if err := instance.SetScanLimit(int(config.SandboxScanLimit)); err != nil {
			return nil, err
		}
		if err := instance.SetContainer(backend, *config.ContainerImage); err != nil {
			return nil, err
		}
		return instance, nil
	}
	if backend == "bubblewrap" {
		instance := sandbox.NewBubblewrapBackend(worker)
		if err := instance.SetScanLimit(int(config.SandboxScanLimit)); err != nil {
			return nil, err
		}
		return instance, nil
	}
	selected, err := sandbox.SelectBackendWithWorker(backend, worker)
	if err != nil {
		return nil, err
	}
	return selected, nil
}

func routeProviderFor(config *Config, kind models.Kind, modelID string, endpoint *string) (models.Provider, error) {
	copied := *config
	return RouteProvider(&copied, kind, modelID, endpoint)
}

func providerBundle(config *Config, filter *secrets.Filter) (models.Provider, *atomic.Uint64, []DefaultModel, error) {
	copied := *config
	copied.ResolveReasoning()
	if copied.Script != nil {
		if copied.ReasoningEffort != nil {
			return nil, nil, nil, errors.New("scripted providers do not support reasoning effort")
		}
		info, err := os.Stat(*copied.Script)
		if err != nil {
			return nil, nil, nil, err
		}
		if info.Size() > 2*1024*1024 {
			return nil, nil, nil, errors.New("provider script exceeds 2 MiB")
		}
		data, err := os.ReadFile(*copied.Script)
		if err != nil {
			return nil, nil, nil, err
		}
		var steps []models.Step
		if protocol.Decode(data, &steps) != nil {
			return nil, nil, nil, errors.New("invalid provider script")
		}
		provider := models.NewScripted(steps)
		if filter != nil {
			return secrets.Wrap(provider, filter), nil, nil, nil
		}
		return provider, nil, nil, nil
	}
	if pinned := copied.PinnedModel; pinned != nil {
		var endpoint *string
		if copied.Provider != nil && *copied.Provider == pinned.Provider {
			endpoint = copied.Endpoint
		}
		provider, err := routeProviderFor(&copied, pinned.Provider, pinned.Model, endpoint)
		if err != nil {
			return nil, nil, nil, err
		}
		if filter != nil {
			provider = secrets.Wrap(provider, filter)
		}
		return provider, nil, nil, nil
	}
	if copied.Provider == nil {
		var provider models.Provider = UnconfiguredProvider{}
		if filter != nil {
			provider = secrets.Wrap(provider, filter)
		}
		return provider, nil, nil, nil
	}
	kind := *copied.Provider
	modelID := copied.ModelID()
	primary, err := routeProviderFor(&copied, kind, modelID, copied.Endpoint)
	if err != nil {
		return nil, nil, nil, err
	}
	defaults := copied.EffectiveDefaultModels()
	routes := defaults.Routes()
	current := -1
	for index, route := range routes {
		if route.Route.Provider == kind && route.Route.Model == modelID {
			current = index
			break
		}
	}
	if current < 0 {
		if filter != nil {
			primary = secrets.Wrap(primary, filter)
		}
		return primary, nil, nil, nil
	}
	providers := []models.Provider{primary}
	available := []DefaultModel{{Provider: kind, Model: modelID, Thinking: copied.ReasoningEffort}}
	slot := func(provider models.Kind, model string) string {
		for _, route := range routes {
			if route.Route.Provider == provider && route.Route.Model == model {
				return route.Slot
			}
		}
		return "route"
	}
	roles := []string{slot(kind, modelID)}
	thinkings := []*models.ReasoningEffort{copied.ReasoningEffort}
	for _, route := range routes[current+1:] {
		candidate := *route.Route
		duplicate := false
		for _, prior := range available {
			if prior.Provider == candidate.Provider && prior.Model == candidate.Model {
				duplicate = true
				break
			}
		}
		if duplicate || !routeAvailable(candidate.Provider, copied.StateDir) {
			continue
		}
		var endpoint *string
		if endpointForKind := copied.EndpointFor(candidate.Provider); endpointForKind != nil {
			endpoint = endpointForKind
		} else if candidate.Provider == kind {
			endpoint = copied.Endpoint
		}
		thinking := ResolveReasoningEffortForEndpoint(candidate.Provider, copied.StateDir, candidate.Model, candidate.Thinking, endpoint)
		routeConfig := copied
		routeConfig.ReasoningEffort = thinking
		nextEndpoint := endpoint
		if candidate.Provider != kind {
			nextEndpoint = nil
		}
		provider, err := routeProviderFor(&routeConfig, candidate.Provider, candidate.Model, nextEndpoint)
		if err != nil {
			return nil, nil, nil, err
		}
		providers = append(providers, provider)
		available = append(available, DefaultModel{Provider: candidate.Provider, Model: candidate.Model, Thinking: thinking})
		roles = append(roles, slot(candidate.Provider, candidate.Model))
		thinkings = append(thinkings, thinking)
	}
	if len(providers) == 1 {
		selected := providers[0]
		if filter != nil {
			selected = secrets.Wrap(selected, filter)
		}
		return selected, nil, nil, nil
	}
	chain, used := quotaFallbackChain(providers)
	ids := make([]models.Kind, len(available))
	for index, route := range available {
		ids[index] = route.Provider
	}
	chain = chain.withProviderIDs(ids).withRoles(roles).withThinking(thinkings)
	var selected models.Provider = chain
	if filter != nil {
		selected = secrets.Wrap(selected, filter)
	}
	return selected, used, available, nil
}

// OpenApplication opens or creates the session named by resume.
func OpenApplication(config Config, worker string, resume *string) (*Application, error) {
	var startup []StartupStep
	started := time.Now()
	mark := func(phase string) {
		now := time.Now()
		startup = append(startup, StartupStep{phase, uint64(now.Sub(started).Milliseconds())})
		started = now
	}
	// The session manifest needs the source digest later. The other steps do not
	// wait for it here.
	go hostsource.SHA256()
	config.ResolveReasoning()
	if err := config.Validate(); err != nil {
		return nil, err
	}
	if err := config.PrepareState(); err != nil {
		return nil, err
	}
	residentBefore, _ := RSSBytes(uint32(os.Getpid()))
	approvalMode, explicitApproval := config.LaunchApprovalPolicy()
	// A read-only host reports the user's choice, not a launch preset.
	if config.ReadOnlyHost {
		explicitApproval = config.ApprovalPolicy != nil
		if explicitApproval {
			approvalMode = *config.ApprovalPolicy
		}
	}
	if !explicitApproval {
		approvalMode = LoadApprovalMode(config.StateDir)
	}
	guard, err := policy.NewGuard(config.GuardPolicy())
	if err != nil {
		return nil, err
	}
	// A read-only host always enforces strict. The user's choice stays.
	if config.ReadOnlyHost {
		guard.SetApprovalPolicy(policy.ApprovalStrict)
	} else {
		guard.SetApprovalPolicy(approvalMode)
		// Session images have an age limit and a size limit.
		PruneSessionImages(config.SessionsDir())
	}
	config.promptGuard = guard
	mark("State and guard preparation")
	primaryProvider, primaryModel, primaryEndpoint := selectRoute(&config)
	mark("Model route selection")

	var id string
	var session *Session
	autoResumed := false
	if resume != nil {
		if !validSessionIdentity(*resume) {
			return nil, errors.New("invalid session identifier")
		}
		if trashContains(config.StateDir, *resume) {
			return nil, errors.New("session is in trash; restore it with /session trash")
		}
		path := SessionPath(config.StateDir, *resume)
		info, err := os.Stat(path)
		if err != nil || !info.Mode().IsRegular() {
			return nil, errors.New("session does not exist")
		}
		session, err = OpenSessionActive(path)
		if err != nil {
			return nil, err
		}
		id = *resume
	} else if config.AutoResume && config.Script == nil {
		for _, candidate := range sessionCandidates(config.StateDir) {
			path := candidate.Path
			opened, err := OpenSessionActive(path)
			if err != nil {
				continue
			}
			records := opened.Records()
			hasMessage := false
			for _, record := range records {
				if recordKind(record) == "message" {
					hasMessage = true
					break
				}
			}
			if len(records) == 0 || !hasMessage || recordKind(records[0]) != "session" {
				cleanup.Close(opened)
				continue
			}
			header, _ := parseObject(records[0])
			workspace, _ := objectString(header, "workspace")
			if workspace != config.Workspace || opened.RequireCompleteCalls() != nil {
				cleanup.Close(opened)
				continue
			}
			id, session, autoResumed = candidate.ID, opened, true
			break
		}
	}
	if session == nil {
		var err error
		id, session, err = CreateNamedSession(filepath.Join(config.StateDir, SessionsDirectory))
		if err != nil {
			return nil, err
		}
	}
	closeSession := func() {
		if session != nil {
			_ = session.Close()
		}
	}
	restoreSessionYolo(&config, id)
	mark("Session open")
	backendName := config.Backend
	if stored := SessionBackend(config.StateDir, id); stored != "" {
		backendName = stored
	}
	backend, err := buildApplicationBackend(&config, worker, backendName)
	if err != nil {
		closeSession()
		return nil, err
	}
	profile := applicationProfile(&config, id)
	environment, err := backend.Create(context.Background(), profile)
	if err != nil {
		closeSession()
		return nil, err
	}
	if environment.Isolation().Filesystem {
		guard.SetSandboxPaths(sandboxPaths(profile.Workspace, profile.ReadOnlyRoots))
	}
	fail := func(err error) (*Application, error) {
		_ = environment.Shutdown()
		closeSession()
		return nil, err
	}
	mark("Execution environment")
	defaultMode := config.Mode
	// The new records share one sync.
	synced := session.DeferSync()
	config, err = initializeSession(config, session)
	if failure := synced(); err == nil {
		err = failure
	}
	if err != nil {
		return fail(err)
	}
	restoreSessionYolo(&config, id)
	config.ResolveReasoning()
	if len(session.Records()) > 0 {
		header, _ := parseObject(session.Records()[0])
		workspace, _ := objectString(header, "workspace")
		if workspace != config.Workspace {
			return fail(errors.New("session belongs to another workspace"))
		}
	}
	filter := secretFilter(&config)
	provider, fallbackUsed, fallbackRoutes, err := providerBundle(&config, filter)
	if err != nil {
		return fail(err)
	}
	mark("Provider setup")
	history, err := session.History()
	mark("History load")
	resident, _ := RSSBytes(uint32(os.Getpid()))
	if err != nil {
		return fail(err)
	}
	hasTool := func(name string) bool {
		return slices.Contains(config.EffectiveTools(), name)
	}
	var jobs *Jobs
	if hasTool("jobs") || hasTool("service") {
		jobs, err = OpenJobs(config.StateDir, id, environment)
		if err != nil {
			return fail(err)
		}
	}
	var tasks *Tasks
	if hasTool("todo") {
		tasks, err = OpenTasks(config.StateDir, id)
		if err != nil {
			if jobs != nil {
				_ = jobs.Shutdown()
			}
			return fail(err)
		}
	}
	questions := NewQuestions(id)
	var workers *Workers
	if hasTool("code_worker") {
		workers = NewWorkers(environment)
	}
	copiedConfig := config
	var configured []agent.Tool
	if copiedConfig.AgentBackend.Source("tools") == agent.SourceSlim {
		composed, err := tools.Compose(copiedConfig.AgentBackend, NativeAssets(&copiedConfig))
		if err != nil {
			return fail(err)
		}
		for _, tool := range composed {
			if slices.Contains(copiedConfig.Tools, tool.Definition().Name) {
				configured = append(configured, tool)
			}
		}
	} else {
		for _, tool := range tools.Builtins() {
			if slices.Contains(copiedConfig.Tools, tool.Definition().Name) {
				configured = append(configured, tool)
			}
		}
	}
	if copiedConfig.ReadOnlyHost {
		configured = append(configured, tools.Inspect())
	}
	if tasks != nil {
		configured = append(configured, tasks)
	}
	if hasTool("ask_user_question") {
		configured = append(configured, questions)
	}
	if hasTool("debugger") {
		configured = append(configured, NewDebugger(&copiedConfig))
	}
	var browserUse *BrowserUse
	if hasTool("browser_use") && BrowserGuidance(&copiedConfig) == "" {
		if browserUse, err = NewBrowserUse(&copiedConfig); err != nil {
			return fail(err)
		}
		configured = append(configured, browserUse)
	}
	var computer *ComputerUse
	if hasTool("computer_use") {
		computer = NewComputerUse(&copiedConfig)
		configured = append(configured, computer)
	}
	if workers != nil {
		configured = append(configured, NewCodeWorker(workers))
	}
	if hasTool("lsp") {
		configured = append(configured, NewLsp(&copiedConfig))
	}
	if hasTool("mcp") {
		configured = append(configured, NewMcp(&copiedConfig))
	}
	if hasTool("web_search") {
		configured = append(configured, NewWeb(copiedConfig.WebNetwork))
	}
	jobBudget := new(atomic.Uint64)
	storeJobBudget(jobBudget, copiedConfig.JobBudgetMS)
	if jobs != nil {
		if hasTool("jobs") {
			configured = append(configured, NewJobTool(jobs, policy.NewToolPolicy(copiedConfig.Mode, copiedConfig.Tools...), jobBudget))
		}
		if hasTool("service") {
			configured = append(configured, NewServiceTool(jobs, policy.NewToolPolicy(copiedConfig.Mode, copiedConfig.Tools...)))
		}
	}
	var delegation *DelegationPool
	if copiedConfig.DelegationEnabled {
		delegation, err = NewDelegationPool(copiedConfig, backend, provider, id)
		if err != nil {
			return fail(err)
		}
		configured = append(configured, NewDelegate(delegation))
	}
	configured = diagnosticsWrap(&copiedConfig, configured)
	var checks *Checks
	if jobs != nil && hasTool("checks") {
		checks = NewChecks(&copiedConfig, jobs)
		configured = checks.Wrap(configured)
		configured = append(configured, checks)
	}
	modules := NewModules()
	configured, err = modules.Activate(context.Background(), copiedConfig.Modules, configured)
	if err != nil {
		if delegation != nil {
			_ = delegation.Shutdown()
		}
		if jobs != nil {
			_ = jobs.Shutdown()
		}
		if tasks != nil {
			_ = tasks.Close()
		}
		return fail(stopModulesAfterError(modules, err))
	}
	deferred := copiedConfig.EffectiveDeferredTools()
	// An enabled browser_use without its extension has no schema to defer.
	if browserUse == nil {
		deferred = slices.DeleteFunc(deferred, func(name string) bool { return name == "browser_use" })
	}
	if hasTool("discover_resources") {
		var resources *Resources
		if copiedConfig.modelResourcesEnabled() {
			resources = NewResources(copiedConfig)
		}
		configured, err = ConfigureToolDiscovery(configured, deferred, resources)
	}
	if err != nil {
		if delegation != nil {
			_ = delegation.Shutdown()
		}
		if jobs != nil {
			_ = jobs.Shutdown()
		}
		if tasks != nil {
			_ = tasks.Close()
		}
		return fail(stopModulesAfterError(modules, err))
	}
	toolPolicy := policy.NewToolPolicy(copiedConfig.Mode, copiedConfig.EffectiveTools()...).
		WithPlanRoots(planRoots(&copiedConfig)...).
		WithGuard(policy.PermissionGuarded, guard).
		WithProfile(policy.OpenProfile(copiedConfig.StateDir))
	if copiedConfig.Yolo && !copiedConfig.ReadOnlyHost {
		toolPolicy = toolPolicy.WithMode(policy.ModeExec).WithGuard(policy.PermissionYolo, nil)
	}
	grants := OpenApprovalGrants(copiedConfig.StateDir, copiedConfig.Workspace)
	approvals := NewApprovalsWithGrants(id, mustJSON(map[string]any{
		"mode": copiedConfig.Mode, "tools": copiedConfig.EffectiveTools(), "backend": copiedConfig.Backend,
		"delegation_enabled": copiedConfig.DelegationEnabled, "max_subagents": copiedConfig.MaxSubagents,
	}), grants)
	liveAgent, err := agent.New(provider, configured, environment, toolPolicy)
	if err != nil {
		if delegation != nil {
			_ = delegation.Shutdown()
		}
		if jobs != nil {
			_ = jobs.Shutdown()
		}
		if tasks != nil {
			_ = tasks.Close()
		}
		return fail(stopModulesAfterError(modules, err))
	}
	if err := liveAgent.SetRetries(int(copiedConfig.ProviderRetries)); err != nil {
		if delegation != nil {
			_ = delegation.Shutdown()
		}
		if jobs != nil {
			_ = jobs.Shutdown()
		}
		if tasks != nil {
			_ = tasks.Close()
		}
		return fail(stopModulesAfterError(modules, err))
	}
	liveAgent.SetComposition(copiedConfig.AgentBackend)
	profileName := "default"
	if copiedConfig.Profile != nil {
		profileName = string(*copiedConfig.Profile)
	}
	var preset *string
	if manifest, ok := parseObject(NativeManifest(&copiedConfig)); ok {
		if value, ok := objectString(manifest, "preset"); ok {
			preset = &value
		}
	}
	liveAgent.SetRequestProfile(&profileName, preset)
	processQuota := uint32(0)
	if copiedConfig.Quota.MaxProcesses != nil {
		processQuota = *copiedConfig.Quota.MaxProcesses
	}
	liveAgent.SetProcessQuota(processQuota)
	liveAgent.SetReasoningTrace(copiedConfig.ReasoningTrace)
	liveAgent.SetApprovals(approvals)
	manager := ConfiguredContextManager(&copiedConfig, provider)
	liveAgent.SetContext(NativeContext(&copiedConfig, provider, manager))
	mark("Tools and modules")
	skills, _ := NewResources(copiedConfig).Skills()
	sortSkillSummaries(skills)
	application := &Application{
		config: copiedConfig, session: session, sessionID: id, autoResumed: autoResumed,
		agent: liveAgent, provider: provider, context: manager, environment: environment,
		recordsRSS: resident - min(resident, residentBefore),
		backend:    backend, secrets: filter, guard: guard, approvals: approvals,
		jobs: jobs, tasks: tasks, questions: questions, workers: workers, browserUse: browserUse, computer: computer,
		delegation: delegation, modules: modules, tools: configured, skills: skills,
		history: history, projectSnapshot: ProjectSnapshot(copiedConfig.Workspace),
		approvalMode: approvalMode, readOnlyHost: copiedConfig.ReadOnlyHost,
		readOnlyReason: copiedConfig.ReadOnlyReason, primaryProvider: primaryProvider,
		primaryModel: primaryModel, primaryEndpoint: primaryEndpoint,
		fallbackUsed: fallbackUsed, fallbackRoutes: fallbackRoutes,
		processQuota: processQuota, defaultMode: defaultMode, backendName: backendName,
		attachments: NewAttachmentCache(), jobBudget: jobBudget,
	}
	if browserUse != nil {
		browserUse.sessionID = application.SessionID
	}
	if computer != nil {
		computer.sessionID = application.SessionID
	}
	mark("Workspace context")
	application.startup = startup
	// Startup holds every skill, module, and journal copy at once. Return the
	// peak pages before the first turn.
	ReleaseFreeMemory()
	if !copiedConfig.ReadOnlyHost {
		application.warm = startWarmup(history)
	}
	return application, nil
}

// StartupStep is one timed phase of opening the application. It encodes as a
// [phase, milliseconds] pair.
type StartupStep struct {
	Phase        string
	Milliseconds uint64
}

// MarshalJSON writes the pair.
func (s StartupStep) MarshalJSON() ([]byte, error) {
	return mustJSON([]any{s.Phase, s.Milliseconds}), nil
}

// StartupSteps lists the timed phases in order.
func (a *Application) StartupSteps() []StartupStep {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return slices.Clone(a.startup)
}

// PrependStartupSteps records the phases of the host before the application.
func (a *Application) PrependStartupSteps(steps ...StartupStep) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.startup = append(steps, a.startup...)
}

func sortSkillSummaries(skills []SkillSummary) {
	slices.SortStableFunc(skills, func(left, right SkillSummary) int { return strings.Compare(left.Name, right.Name) })
}

// Close shuts down the session resources and stores.
func (a *Application) Close() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.warm.stop()
	var failures []error
	if a.approvals != nil {
		failures = append(failures, a.approvals.Close())
	}
	if a.questions != nil {
		failures = append(failures, a.questions.Close())
	}
	if a.tasks != nil {
		failures = append(failures, a.tasks.Close())
	}
	if a.jobs != nil {
		failures = append(failures, a.jobs.Shutdown())
	}
	if a.delegation != nil {
		failures = append(failures, a.delegation.Shutdown())
	}
	if a.modules != nil {
		failures = append(failures, a.modules.Shutdown())
	}
	if a.browserUse != nil {
		a.browserUse.Close()
	}
	if a.workers != nil {
		a.workers.Shutdown()
	}
	if a.environment != nil {
		failures = append(failures, a.environment.Shutdown())
	}
	if a.session != nil {
		failures = append(failures, a.session.Close())
		a.session = nil
	}
	return errors.Join(failures...)
}

// WithConfig reads the live configuration under the application lock.
func (a *Application) WithConfig(read func(*Config) error) error {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return read(&a.config)
}

// ReplaceConfig swaps the live configuration value.
func (a *Application) ReplaceConfig(config Config) {
	a.mu.Lock()
	a.config = config
	a.mu.Unlock()
}

// SessionID is the active session identity.
func (a *Application) SessionID() string {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.sessionID
}

// LoadedRecords returns the records of the active session journal at path, or
// false when the caller must read the file.
func (a *Application) LoadedRecords(path string) (LoadedJournal, bool) {
	if !a.mu.TryRLock() {
		return LoadedJournal{}, false
	}
	defer a.mu.RUnlock()
	if a.session == nil {
		return LoadedJournal{}, false
	}
	return a.session.loadedRecords(path)
}

// AutoResumed reports automatic startup resume.
func (a *Application) AutoResumed() bool {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.autoResumed
}

// Config returns a shallow copy of the live configuration.
func (a *Application) Config() Config {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.config
}

// Environment returns the live sandbox environment.
func (a *Application) Environment() sandbox.Environment { return a.environment }

// Approvals returns the session approval gate.
func (a *Application) Approvals() *Approvals { return a.approvals }

// Guard returns the session guard.
func (a *Application) Guard() *policy.Guard { return a.guard }

// Agent returns the live agent.
func (a *Application) Agent() *agent.Agent { return a.agent }

// ContextManager returns the host context manager.
func (a *Application) ContextManager() *ContextManager { return a.context }

// Session returns the active journal.
func (a *Application) Session() *Session { return a.session }

// Jobs returns the managed jobs store, when enabled.
func (a *Application) Jobs() *Jobs { return a.jobs }

// Tasks returns the task store, when enabled.
func (a *Application) Tasks() *Tasks { return a.tasks }

// Questions returns the question store.
func (a *Application) Questions() *Questions { return a.questions }

// Delegation returns the delegation pool, when enabled.
func (a *Application) Delegation() *DelegationPool { return a.delegation }

// Tools returns the configured tools.
func (a *Application) Tools() []agent.Tool { return slices.Clone(a.tools) }

// Skills returns the skill summaries.
func (a *Application) Skills() []SkillSummary { return slices.Clone(a.skills) }

// ReadOnlyHost reports forced host inspection mode.
func (a *Application) ReadOnlyHost() bool { return a.readOnlyHost }

// ReadOnlyReason is the forced host-inspection reason.
func (a *Application) ReadOnlyReason() *string {
	if a.readOnlyReason == nil {
		return nil
	}
	value := *a.readOnlyReason
	return &value
}

// ApprovalPolicy is the current approval mode.
func (a *Application) ApprovalPolicy() policy.ApprovalMode { return a.approvalMode }

// Model is the active model metadata.
func (a *Application) Model() models.ModelInfo { return a.provider.Model() }

// Provider is the active provider.
func (a *Application) Provider() models.Provider { return a.provider }

// PrimaryRoute is the route configured before automatic selection.
func (a *Application) PrimaryRoute() (*models.Kind, *string, *string) {
	return a.primaryProvider, a.primaryModel, a.primaryEndpoint
}

// FallbackRoutes are the configured fallback routes.
func (a *Application) FallbackRoutes() []DefaultModel { return slices.Clone(a.fallbackRoutes) }

// FallbackUsed returns the atomic route index, when fallback is active.
func (a *Application) FallbackUsed() *atomic.Uint64 { return a.fallbackUsed }

// Secrets returns the workspace secret filter.
func (a *Application) Secrets() *secrets.Filter { return a.secrets }

// EffectiveBackend returns the session backend, accounting for a stored override.
func (a *Application) EffectiveBackend() string {
	if stored := SessionBackend(a.config.StateDir, a.sessionID); stored != "" {
		return stored
	}
	return a.config.Backend
}

// PendingImages stores attachments for the next prompt.
func (a *Application) PendingImages() []models.ImagePart { return slices.Clone(a.pendingImages) }

// SetPendingImages sets attachments for the next prompt.
func (a *Application) SetPendingImages(images []models.ImagePart) {
	a.pendingImages = slices.Clone(images)
}

// ClearPendingImages consumes pending attachments.
func (a *Application) ClearPendingImages() []models.ImagePart {
	images := slices.Clone(a.pendingImages)
	a.pendingImages = nil
	return images
}

// History returns an independent copy of the live model history.
func (a *Application) History() []models.Message {
	a.mu.RLock()
	defer a.mu.RUnlock()
	out := slices.Clone(a.history)
	for index := range out {
		out[index] = cloneMessage(out[index])
	}
	return out
}

// ReplaceHistory swaps the live history without borrowing caller-owned data.
func (a *Application) ReplaceHistory(history []models.Message) {
	a.mu.Lock()
	defer a.mu.Unlock()
	owned := slices.Clone(history)
	for index := range owned {
		owned[index] = cloneMessage(owned[index])
	}
	a.replaceHistoryLocked(owned)
}

// BeginTurn reserves the next turn and opens its steering mailbox, so steering
// that arrives before the run starts is accepted.
func (a *Application) BeginTurn() (string, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.beginTurnLocked()
}

func (a *Application) beginTurnLocked() (string, error) {
	if a.reservedTurn != "" {
		return "", errors.New("a turn is active; cancel or wait")
	}
	turn := a.turnOverride
	if turn == "" {
		turn = fmt.Sprintf("%s-%d", a.sessionID, a.session.RecordCount())
	}
	if err := a.agent.Steering().Begin(turn); err != nil {
		return "", err
	}
	a.turnOverride, a.reservedTurn = "", turn
	return turn, nil
}

// RunPrompt executes one interaction, emitting agent events to events. It runs
// the reserved turn, or reserves one. The application lock is not held while the
// agent runs; the caller must not read session state until it returns.
func (a *Application) RunPrompt(ctx context.Context, text string, events chan<- agent.Event) (string, error) {
	ctx = models.WithConversation(ctx, a.SessionID())
	for _, notice := range a.PrepareRoute() {
		if err := emitApplicationEvent(events, protocol.NoticeEvent{Message: notice}); err != nil {
			return "", err
		}
	}
	prepared := protocol.Trace(protocol.TraceTurnSetup)
	turn, skills, err := a.prepareTurn(text)
	prepared()
	if err != nil {
		return "", err
	}
	defer func() {
		defer protocol.Trace(protocol.TraceTurnFinish)()
		a.agent.Steering().Finish()
		// The turn no longer borrows journal records. Release the bodies that
		// a new checkpoint covers before the session becomes idle.
		if _, err := a.session.ArchiveIdle(); err != nil {
			_ = emitApplicationEvent(events, protocol.NoticeEvent{
				Message: "Idle archive update failed; original records retained: " + err.Error()})
		}
		a.mu.Lock()
		if history, err := a.session.History(); err == nil {
			a.replaceHistoryLocked(history)
		}
		a.reservedTurn = ""
		a.mu.Unlock()
	}()
	a.mu.RLock()
	input, output, _, _ := a.session.UsageTotals()
	a.mu.RUnlock()
	for _, notice := range a.historyNotices(turn.History) {
		if err := emitApplicationEvent(events, protocol.NoticeEvent{Message: notice}); err != nil {
			return "", err
		}
	}
	for _, skill := range skills {
		if err := emitApplicationEvent(events, protocol.SkillEvent{Name: skill.Name, Content: skill.Text}); err != nil {
			return "", err
		}
	}
	notify := func(message string) {
		if message != "" {
			_ = emitApplicationEvent(events, protocol.NoticeEvent{Message: message})
		}
	}
	reply, err := a.runTurn(ctx, turn, events, notify)
	notify(a.quotaEnding(err))
	a.recordTurnUsage(input, output)
	if err == nil {
		notify(a.promoteFallback())
	}
	return reply, err
}

// runTurn runs the turn and replays it once on the next default route when the
// first route rejects it at admission. Such a rejection has no output and no
// tool effects.
func (a *Application) runTurn(ctx context.Context, turn *agent.Turn, events chan<- agent.Event, notify func(string)) (string, error) {
	a.mu.RLock()
	id, retry := a.reservedTurn, a.config.AutoContinueOnQuota
	a.mu.RUnlock()
	history := slices.Clone(turn.History)
	images := a.ClearPendingImages()
	a.agent.AttachImages(images)
	var replacement *agent.Turn
	var notice string
	if retry {
		turn.Replay = func(cause error) bool {
			if ctx.Err() != nil || !routeRejected(cause) {
				return false
			}
			a.mu.Lock()
			defer a.mu.Unlock()
			next, ok := a.nextRouteLocked()
			if !ok {
				return false
			}
			previous := modelLabel(*a.config.Provider, a.config.ModelID())
			if a.followRouteLocked(next) != nil || a.agent.Steering().Begin(id) != nil {
				return false
			}
			system := turn.System
			if value, err := SystemWithSnapshot(&a.config, a.projectSnapshot); err == nil {
				system = value
				if a.config.DelegationEnabled {
					system += DelegationInstructions(int(a.config.MaxSubagents))
				}
			}
			replacement = &agent.Turn{System: system, Prompt: turn.Prompt, History: history, Store: turn.Store}
			notice = fmt.Sprintf("Route %s cannot serve this request; retried with %s. Set auto_continue_on_quota to false to stop automatic route changes.",
				previous, modelLabel(next.Provider, next.Model))
			return true
		}
	}
	reply, err := a.agent.Run(ctx, turn, events)
	if replacement == nil {
		return reply, err
	}
	notify(notice)
	a.agent.AttachImages(images)
	return a.agent.Run(ctx, replacement, events)
}

// routeRejected reports a model rejection that another route can serve.
func routeRejected(err error) bool {
	var final *agent.FinalizationError
	var failure *models.Error
	return !errors.As(err, &final) && errors.As(err, &failure) && failure.IsRouteUnavailable()
}

// recordTurnUsage adds the tokens of one turn to the local history of the
// account that served it. The history is a display aid, so failures are dropped.
func (a *Application) recordTurnUsage(inputBefore, outputBefore uint64) {
	defer protocol.Trace(protocol.TraceTurnFinish)()
	a.mu.RLock()
	input, output, _, _ := a.session.UsageTotals()
	provider, stateDir := models.Codex, a.config.StateDir
	if a.config.Provider != nil {
		provider = *a.config.Provider
	}
	a.mu.RUnlock()
	input, output = input-min(input, inputBefore), output-min(output, outputBefore)
	if input == 0 && output == 0 {
		return
	}
	pool, now := provider.CredentialID(), models.Now()
	var account *string
	if snapshot, err := CredentialStore(stateDir).Snapshot(); err == nil {
		if active, ok := snapshot.Active(pool, now); ok {
			account = &active.ID
		}
	}
	_ = NewUsageHistory(stateDir).Record(now, pool, account, input, output)
}

func (a *Application) prepareTurn(text string) (_ *agent.Turn, _ []Invocation, err error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	id := a.reservedTurn
	if id == "" {
		if id, err = a.beginTurnLocked(); err != nil {
			return nil, nil, err
		}
	}
	defer func() {
		if err != nil {
			a.agent.Steering().Finish()
			a.reservedTurn = ""
		}
	}()
	defer a.session.releaseDecoded() // the resume is over
	if _, err := a.session.RecoverContextCheckpoint(); err != nil {
		return nil, nil, err
	}
	history, err := a.session.History()
	if err != nil {
		return nil, nil, err
	}
	system, err := SystemWithSnapshot(&a.config, a.projectSnapshot)
	if err != nil {
		return nil, nil, err
	}
	if a.config.DelegationEnabled {
		system += DelegationInstructions(int(a.config.MaxSubagents))
	}
	prompt, skills := ExpandMentionsWithHistory(&a.config, text, history)
	a.replaceHistoryLocked(history)
	if a.jobs != nil {
		a.jobs.SetTurn(id)
	}
	config := a.config
	a.agent.SetProvider(a.provider, NativeContext(&config, a.provider, a.context))
	return &agent.Turn{System: system, Prompt: prompt, History: slices.Clone(history), Store: a.session}, skills, nil
}

func emitApplicationEvent(events chan<- agent.Event, event agent.Event) error {
	if events == nil {
		return nil
	}
	select {
	case events <- event:
		return nil
	case <-time.After(5 * time.Second):
		return errors.New("event consumer stalled")
	}
}
