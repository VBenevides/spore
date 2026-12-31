// Model route construction and account rotation. Route identity is host
// configuration; an account is only a credential, never a sandbox authority.
package harness

import (
	"context"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// UnconfiguredProvider is inert until an operator selects a live route.
type UnconfiguredProvider struct{}

func (UnconfiguredProvider) Model() models.ModelInfo {
	return models.ModelInfo{ID: "none", ContextTokens: 32_000, OutputTokens: 4096, Tools: false}
}
func (UnconfiguredProvider) SupportsImages() bool              { return false }
func (UnconfiguredProvider) WithoutReasoning() models.Provider { return nil }
func (UnconfiguredProvider) Stream(context.Context, models.Request, chan<- models.Event) (models.Reply, error) {
	return models.Reply{}, models.InvalidError("no model selected")
}

type cachedCapabilities struct {
	fetchedAt time.Time
	models    map[string]*bool
}

type capabilityIdentity struct {
	endpoint string
	digest   string
}

var capabilityCache = struct {
	mu      sync.Mutex
	entries map[capabilityIdentity]cachedCapabilities
}{entries: map[capabilityIdentity]cachedCapabilities{}}

func capabilityKey(endpoint string, key models.Secret) capabilityIdentity {
	return capabilityIdentity{endpoint: endpoint, digest: key.Digest()}
}

// APIKeyProvider resolves provider keys at request time so an unauthenticated
// client can open /login.
type APIKeyProvider struct {
	config           Config
	model            models.ModelInfo
	supportsImages   bool
	plan             *models.ReasoningPlan
	limits           *[2]uint
	disableReasoning bool
}

// NewAPIKeyProvider builds the provider of one non-subscription route.
func NewAPIKeyProvider(config Config) (*APIKeyProvider, error) {
	kind := models.Codex
	if config.Provider != nil {
		kind = *config.Provider
	}
	provider, err := models.NewHTTPProvider(kind, config.ModelID(), models.NewSecret(""), endpointString(config.Endpoint), "")
	if err != nil {
		return nil, err
	}
	var plan *models.ReasoningPlan
	var limits *[2]uint
	if kind == models.OpenCode || kind == models.OpenCodeGo {
		if contextTokens, outputTokens, ok := DiscoveryLimits(kind, config.StateDir, config.ModelID()); ok {
			if err := provider.SetLimits(contextTokens, outputTokens); err != nil {
				return nil, err
			}
			limits = &[2]uint{contextTokens, outputTokens}
		}
		if discovered := ReasoningPlanFromCache(kind, config.StateDir, config.ModelID()); discovered != nil {
			plan = discovered
			provider.SetReasoningPlan(discovered)
		}
	}
	if _, compatible := kind.Endpoint(); compatible && config.ReasoningEffort != nil {
		if discovered := CompatibleReasoningPlan(kind, config.StateDir, config.Endpoint, config.ModelID()); discovered != nil {
			plan = discovered
			provider.SetReasoningPlan(discovered)
		}
	}
	if err := provider.SetReasoning(config.ReasoningEffort); err != nil {
		return nil, err
	}
	return &APIKeyProvider{
		config: config, model: provider.Model(), supportsImages: provider.SupportsImages(),
		plan: plan, limits: limits,
	}, nil
}

func endpointString(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

func (p *APIKeyProvider) Model() models.ModelInfo { return p.model }
func (p *APIKeyProvider) SupportsImages() bool    { return p.supportsImages }
func (p *APIKeyProvider) WithoutReasoning() models.Provider {
	copied := *p
	copied.disableReasoning = true
	return &copied
}

func (p *APIKeyProvider) environmentKey() (string, bool, error) {
	kind := models.Codex
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	if _, compatible := kind.Endpoint(); compatible {
		snapshot, err := CredentialStore(p.config.StateDir).Snapshot()
		if err != nil {
			return "", false, err
		}
		if snapshot.SelectedID(kind.CredentialID()) != "" {
			return "", false, nil
		}
	}
	if name := kind.APIKeyVariable(); name != "" {
		value, present := os.LookupEnv(name)
		if present {
			return value, true, nil
		}
	}
	return "", false, nil
}

func (p *APIKeyProvider) tryEnvironment(ctx context.Context, value string, request models.Request, events chan<- models.Event) (*models.Reply, error) {
	key, err := models.ResolveKey(nil, &value, nil)
	if err != nil {
		return nil, err
	}
	reply, err := p.attempt(ctx, key, nil, nil, request, events)
	if err != nil {
		return nil, err
	}
	return &reply, nil
}

func modelsAsError(err error, target **models.Error) bool {
	failure, ok := err.(*models.Error)
	if ok {
		*target = failure
	}
	return ok
}

func (p *APIKeyProvider) storedCredential(ctx context.Context, store models.CredentialStore, current models.Account) (models.Secret, *string, *string, error) {
	now := models.Now()
	credential := current.Credential
	if credential.APIKey != nil {
		return credential.APIKey.Key, nil, nil, nil
	}
	if credential.OAuth == nil {
		return models.Secret{}, nil, nil, models.InvalidError("selected account contains the wrong credential type")
	}
	kind := models.Codex
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	if kind != models.OpenCodeGo {
		return models.Secret{}, nil, nil, models.InvalidError(models.SubscriptionRoute)
	}
	if credential.OAuth.ExpiresAt <= now {
		refreshed, err := RefreshAccount(ctx, store, kind, current.ID)
		if err != nil {
			return models.Secret{}, nil, nil, err
		}
		credential = refreshed
	}
	if credential.OAuth == nil {
		return models.Secret{}, nil, nil, models.InvalidError("OpenCode Go refresh returned the wrong credential type")
	}
	return credential.OAuth.Access, credential.OAuth.AccountID, credential.OAuth.OrgID, nil
}

// Stream tries the environment key, selected account, and rotating accounts.
func (p *APIKeyProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	if ctx.Err() != nil {
		return models.Reply{}, models.ErrCancelled
	}
	environment, present, err := p.environmentKey()
	if err != nil {
		return models.Reply{}, err
	}
	// The last quota rejection explains an exhausted route.
	exhausted := error(models.ErrQuota)
	if present {
		reply, err := p.tryEnvironment(ctx, environment, request, events)
		var failure *models.Error
		switch {
		case err == nil:
			return *reply, nil
		case p.config.DefaultModels != nil && modelsAsError(err, &failure) && failure.IsQuota() && ctx.Err() == nil:
			exhausted = err
		default:
			return models.Reply{}, err
		}
	}
	store := CredentialStore(p.config.StateDir)
	kind := models.Codex
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	provider := kind.CredentialID()
	now := models.Now()
	snapshot, err := store.Snapshot()
	if err != nil {
		return models.Reply{}, err
	}
	pool := snapshot.Accounts(provider)
	account, hasAccount := snapshot.Active(provider, now)
	if present && hasAccount {
		_ = models.Send(ctx, events, models.ActivityEvent{Activity: protocol.SwitchingAccount})
	}
	var selected *models.Account
	if hasAccount {
		selected = &account
	}
	reply, err := p.tryAccounts(ctx, store, selected, len(pool), now, request, events)
	if err != nil || reply != nil {
		if reply != nil {
			return *reply, nil
		}
		return models.Reply{}, err
	}
	if _, compatible := kind.Endpoint(); compatible && !present && len(pool) == 0 {
		return p.attempt(ctx, models.NewSecret(""), nil, nil, request, events)
	}
	return models.Reply{}, exhausted
}

func (p *APIKeyProvider) tryAccounts(ctx context.Context, store models.CredentialStore, account *models.Account, pool int, now uint64, request models.Request, events chan<- models.Event) (*models.Reply, error) {
	kind := models.Codex
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	provider := kind.CredentialID()
	attempts := 1
	if p.config.ProviderRotation {
		attempts = max(pool, 1)
	}
	var rejected error
	for range attempts {
		if account == nil {
			break
		}
		current := *account
		_ = store.Touch(provider, current.ID, models.Now())
		key, accountID, orgID, err := p.storedCredential(ctx, store, current)
		if err != nil {
			return nil, err
		}
		reply, err := p.attempt(ctx, key, accountID, orgID, request, events)
		if err == nil {
			return &reply, nil
		}
		var failure *models.Error
		if p.config.ProviderRotation && modelsAsError(err, &failure) && failure.IsQuota() {
			rejected = err
			if err := store.MarkQuota(provider, current.ID, now); err != nil {
				return nil, err
			}
			snapshot, err := store.Snapshot()
			if err != nil {
				return nil, err
			}
			next, ok := snapshot.NextUsable(provider, current.ID, now)
			if ok && ctx.Err() == nil {
				_ = models.Send(ctx, events, models.ActivityEvent{Activity: protocol.SwitchingAccount})
				account = &next
			} else {
				account = nil
			}
			continue
		}
		return nil, err
	}
	return nil, rejected
}

func (p *APIKeyProvider) imageSupport(ctx context.Context, key models.Secret, cancelDisabled bool) (bool, bool, error) {
	if ctx.Err() != nil {
		return false, false, models.ErrCancelled
	}
	kind := models.Compatible
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	identity := capabilityKey(endpointString(p.config.Endpoint), key)
	capabilityCache.mu.Lock()
	if entry, ok := capabilityCache.entries[identity]; ok && time.Since(entry.fetchedAt) < time.Duration(CompatibleDiscoveryCacheTTL)*time.Second {
		support, present := entry.models[p.config.ModelID()]
		capabilityCache.mu.Unlock()
		if present && support != nil {
			return *support, true, nil
		}
		if present {
			return false, false, nil
		}
		return false, false, nil
	}
	capabilityCache.mu.Unlock()
	list, err := models.FetchModels(ctx, kind, key, endpointString(p.config.Endpoint))
	if ctx.Err() != nil {
		return false, false, models.ErrCancelled
	}
	if err != nil {
		return false, false, nil
	}
	table := map[string]*bool{}
	for _, entry := range list {
		table[entry.ID] = entry.SupportsImages
	}
	support := table[p.config.ModelID()]
	capabilityCache.mu.Lock()
	if len(capabilityCache.entries) >= 8 {
		if _, exists := capabilityCache.entries[identity]; !exists {
			capabilityCache.entries = map[capabilityIdentity]cachedCapabilities{}
		}
	}
	capabilityCache.entries[identity] = cachedCapabilities{fetchedAt: time.Now(), models: table}
	capabilityCache.mu.Unlock()
	if support != nil {
		return *support, true, nil
	}
	return false, false, nil
}

func (p *APIKeyProvider) stripUnsupportedImages(ctx context.Context, request *models.Request, key models.Secret) error {
	if err := request.CheckImages(); err != nil {
		return err
	}
	support, ok, err := p.imageSupport(ctx, key, false)
	if err != nil {
		return err
	}
	if !ok || support {
		return nil
	}
	request.Messages = slices.Clone(request.Messages)
	for i := range request.Messages {
		message := &request.Messages[i]
		if len(message.Images) > 0 && message.Text == "" {
			message.Text = "[Image omitted: the selected model does not accept images.]"
		}
	}
	request.StripImages()
	return nil
}

func (p *APIKeyProvider) attempt(ctx context.Context, key models.Secret, accountID, orgID *string, request models.Request, events chan<- models.Event) (models.Reply, error) {
	if ctx.Err() != nil {
		return models.Reply{}, models.ErrCancelled
	}
	kind := models.Codex
	if p.config.Provider != nil {
		kind = *p.config.Provider
	}
	if _, compatible := kind.Endpoint(); compatible && request.HasImages() {
		if err := p.stripUnsupportedImages(ctx, &request, key); err != nil {
			return models.Reply{}, err
		}
	}
	id := ""
	if accountID != nil {
		id = *accountID
	}
	provider, err := models.NewHTTPProvider(kind, p.config.ModelID(), key, endpointString(p.config.Endpoint), id)
	if err != nil {
		return models.Reply{}, err
	}
	if orgID != nil {
		provider.OrgID = *orgID
	}
	provider.NoReasoningReplay = !p.config.ReasoningTrace
	if p.config.AgentBackend.Source("transport") == agent.SourceSlim {
		provider.PiCompatibility = true
	}
	if p.limits != nil {
		if err := provider.SetLimits(p.limits[0], p.limits[1]); err != nil {
			return models.Reply{}, err
		}
	}
	if p.plan != nil {
		provider.SetReasoningPlan(p.plan)
	}
	var selected models.Provider = provider
	if p.disableReasoning {
		selected = provider.WithoutReasoning()
	} else if err := provider.SetReasoning(p.config.ReasoningEffort); err != nil {
		return models.Reply{}, err
	}
	return selected.Stream(ctx, request, events)
}

// routeProvider builds one route from configuration without an agent or history.
func RouteProvider(config *Config, kind models.Kind, modelID string, endpoint *string) (models.Provider, error) {
	if kind.Subscription() {
		store := CredentialStore(config.StateDir)
		provider, err := models.NewSubscriptionProvider(kind, modelID, store, endpointString(endpoint))
		if err != nil {
			return nil, err
		}
		provider.Rotation = config.DefaultModels != nil || config.ProviderRotation
		if err := provider.SetReasoning(config.ReasoningEffort); err != nil {
			return nil, err
		}
		if config.AgentBackend.Source("transport") == agent.SourceSlim {
			provider.PiCompatibility = true
		}
		return provider, nil
	}
	compatible := compatibleEndpoint(config, kind)
	copied := *config
	copied.Provider = &kind
	modelValue := modelID
	copied.Model = &modelValue
	if _, ok := kind.Endpoint(); ok {
		copied.Endpoint = compatible
	} else {
		copied.Endpoint = endpoint
	}
	copied.ProviderRotation = copied.ProviderRotation || copied.DefaultModels != nil
	return NewAPIKeyProvider(copied)
}

type QuotaFallbackProvider struct {
	routes      []models.Provider
	providerIDs []models.Kind
	roles       []string
	thinkings   []*models.ReasoningEffort
	activeRoute *atomic.Uint64
}

func quotaFallbackChain(routes []models.Provider) (*QuotaFallbackProvider, *atomic.Uint64) {
	if len(routes) == 0 {
		panic("fallback chain needs a route")
	}
	used := &atomic.Uint64{}
	return &QuotaFallbackProvider{routes: routes, activeRoute: used}, used
}

func (p *QuotaFallbackProvider) withProviderIDs(ids []models.Kind) *QuotaFallbackProvider {
	if len(ids) != len(p.routes) {
		panic("provider ids must match routes")
	}
	p.providerIDs = ids
	return p
}

func (p *QuotaFallbackProvider) withRoles(roles []string) *QuotaFallbackProvider {
	if len(roles) != len(p.routes) {
		panic("roles must match routes")
	}
	p.roles = roles
	return p
}

func (p *QuotaFallbackProvider) withThinking(thinkings []*models.ReasoningEffort) *QuotaFallbackProvider {
	if len(thinkings) != len(p.routes) {
		panic("thinking must match routes")
	}
	p.thinkings = thinkings
	return p
}

func (p *QuotaFallbackProvider) active() int {
	index := p.activeRoute.Load()
	if index >= uint64(len(p.routes)) {
		return 0
	}
	return int(index)
}

func (p *QuotaFallbackProvider) Model() models.ModelInfo { return p.routes[p.active()].Model() }
func (p *QuotaFallbackProvider) SupportsImages() bool    { return p.routes[p.active()].SupportsImages() }

func (p *QuotaFallbackProvider) WithoutReasoning() models.Provider {
	routes := make([]models.Provider, len(p.routes))
	for i, route := range p.routes {
		if quiet := route.WithoutReasoning(); quiet != nil {
			routes[i] = quiet
		} else {
			routes[i] = route
		}
	}
	return &QuotaFallbackProvider{
		routes: routes, providerIDs: p.providerIDs, roles: p.roles, thinkings: p.thinkings,
		activeRoute: p.activeRoute,
	}
}

func quotaModel(err error) bool {
	failure, ok := err.(*models.Error)
	return ok && failure.IsQuota()
}

func fitsRoute(route models.Provider, request models.Request) bool {
	model := route.Model()
	needed := uint64(request.EstimatedTokens()) + uint64(request.MaxOutputTokens)
	return model.ContextTokens == 0 || needed <= uint64(model.ContextTokens)
}

func (p *QuotaFallbackProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	index := p.active()
	var exhausted []models.Kind
	if len(p.providerIDs) > index {
		exhausted = append(exhausted, p.providerIDs[:index]...)
	}
	for index < len(p.routes) {
		route := p.routes[index]
		routed := request
		model := route.Model()
		if model.OutputTokens > 0 {
			routed.MaxOutputTokens = min(routed.MaxOutputTokens, model.OutputTokens)
		}
		if !route.SupportsImages() {
			routed.StripImages()
		}
		reply, err := route.Stream(ctx, routed, events)
		if err != nil && quotaModel(err) && ctx.Err() == nil {
			if index < len(p.providerIDs) {
				exhausted = append(exhausted, p.providerIDs[index])
			}
			next := -1
			for candidate := index + 1; candidate < len(p.routes); candidate++ {
				if candidate < len(p.providerIDs) && slices.Contains(exhausted, p.providerIDs[candidate]) {
					continue
				}
				if !fitsRoute(p.routes[candidate], request) {
					continue
				}
				next = candidate
				break
			}
			if next < 0 {
				return models.Reply{}, err
			}
			_ = models.Send(ctx, events, models.ActivityEvent{Activity: protocol.SwitchingModel})
			index = next
			p.activeRoute.Store(uint64(index))
			var provider *string
			if index < len(p.providerIDs) {
				name := ProviderName(p.providerIDs[index])
				provider = &name
			}
			var role *string
			if index < len(p.roles) {
				value := p.roles[index]
				role = &value
			}
			var thinking *models.ReasoningEffort
			if index < len(p.thinkings) {
				thinking = p.thinkings[index]
			}
			_ = models.Send(ctx, events, models.RouteEvent{
				Provider: provider, Model: p.routes[index].Model().ID, Role: role,
				Thinking: thinking, ContextTokens: p.routes[index].Model().ContextTokens,
			})
			continue
		}
		return reply, err
	}
	return models.Reply{}, models.ErrQuota
}

var _ models.Provider = (*APIKeyProvider)(nil)
var _ models.Provider = (*QuotaFallbackProvider)(nil)
