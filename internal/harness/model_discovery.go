// Private model-list cache. A cached identity is evidence about a route, not authority.
package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Discovery cache limits.
const (
	DiscoveryCacheVersion       = 2
	DiscoveryCacheTTL           = 86_400
	CompatibleDiscoveryCacheTTL = 300
	DiscoveryMaxRoutes          = 16
	discoveryMaxFileBytes       = 512 * 1024
	discoveryRefreshLockTimeout = 35 * time.Second
	discoveryRefreshTimeout     = 60 * time.Second
	compatibleFailureSeconds    = 30
)

// DiscoveryCache is the route-keyed disk cache.
type DiscoveryCache struct {
	Version uint32                    `json:"version"`
	Routes  map[string]DiscoveryEntry `json:"routes"`
}

// DiscoveryEntry is one cached route list.
type DiscoveryEntry struct {
	FetchedAt uint64               `json:"fetched_at"`
	Models    []models.RemoteModel `json:"models"`
}

func discoveryFresh(entry DiscoveryEntry, at uint64) bool {
	return at < entry.FetchedAt || at-entry.FetchedAt < DiscoveryCacheTTL
}

// DiscoveryReport is one model-list answer.
type DiscoveryReport struct {
	Route     string
	FromCache bool
	Models    []models.RemoteModel
	FetchedAt *uint64
}

func discoveryPath(stateDir string) string {
	return filepath.Join(stateDir, "model-discovery.json")
}

func emptyDiscoveryCache() DiscoveryCache {
	return DiscoveryCache{Version: DiscoveryCacheVersion, Routes: map[string]DiscoveryEntry{}}
}

func decodeDiscoveryEntry(raw jsontext.Value) (DiscoveryEntry, error) {
	fields, ok := parseObject(raw)
	if !ok {
		return DiscoveryEntry{}, errors.New("model discovery entry is not an object")
	}
	for name := range fields {
		if name != "fetched_at" && name != "models" {
			return DiscoveryEntry{}, errors.New("model discovery entry has an unknown field")
		}
	}
	fetched, present := fields["fetched_at"]
	if !present {
		return DiscoveryEntry{}, errors.New("model discovery entry is missing fetched_at")
	}
	at, ok := valueUint(fetched)
	if !ok {
		return DiscoveryEntry{}, errors.New("model discovery entry has an invalid fetched_at")
	}
	modelsValue, present := fields["models"]
	if !present || modelsValue.Kind() != '[' {
		return DiscoveryEntry{}, errors.New("model discovery entry is missing models")
	}
	var entries []jsontext.Value
	if err := json.Unmarshal(modelsValue, &entries); err != nil {
		return DiscoveryEntry{}, err
	}
	var list []models.RemoteModel
	for _, item := range entries {
		entry, ok := parseObject(item)
		if !ok {
			return DiscoveryEntry{}, errors.New("model discovery model is not an object")
		}
		if _, ok := objectString(entry, "id"); !ok {
			return DiscoveryEntry{}, errors.New("model discovery model is missing id")
		}
		var model models.RemoteModel
		if err := json.Unmarshal(item, &model); err != nil {
			return DiscoveryEntry{}, err
		}
		list = append(list, model)
	}
	return DiscoveryEntry{FetchedAt: at, Models: list}, nil
}

// LoadDiscovery reads the private cache. Damaged entries are ignored one by one.
func LoadDiscovery(stateDir string) DiscoveryCache {
	cache := emptyDiscoveryCache()
	path := discoveryPath(stateDir)
	meta, err := os.Stat(path)
	if err != nil || meta.Size() > discoveryMaxFileBytes {
		return cache
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return cache
	}
	root, ok := parseObject(data)
	if !ok {
		return cache
	}
	version, present := root["version"]
	if !present {
		return cache
	}
	if v, ok := valueUint(version); !ok || v != DiscoveryCacheVersion {
		return cache
	}
	routes, ok := objectObject(root, "routes")
	if !ok {
		return cache
	}
	for route, raw := range routes {
		entry, err := decodeDiscoveryEntry(raw)
		if err == nil {
			cache.Routes[route] = entry
		}
	}
	return cache
}

func saveDiscovery(stateDir string, cache *DiscoveryCache) error {
	data, err := protocol.Encode(cache)
	if err != nil {
		return models.InvalidError("model cache serialization failed")
	}
	temporary, err := os.CreateTemp(stateDir, ".model-discovery-*")
	if err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	name := temporary.Name()
	defer cleanup.Remove(name)
	defer cleanup.Close(temporary)
	if err := temporary.Chmod(0o600); err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	if _, err := temporary.Write(data); err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	if err := temporary.Sync(); err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	if err := temporary.Close(); err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	if err := os.Rename(name, discoveryPath(stateDir)); err != nil {
		return &models.Error{Kind: models.IO, Err: err}
	}
	return nil
}

// InvalidateDiscovery marks one route's list stale while keeping last-known models.
func InvalidateDiscovery(stateDir string, kind models.Kind) error {
	route := kind.CredentialID()
	cache := LoadDiscovery(stateDir)
	entry, ok := cache.Routes[route]
	if !ok || entry.FetchedAt == 0 {
		return nil
	}
	entry.FetchedAt = 0
	cache.Routes[route] = entry
	return saveDiscovery(stateDir, &cache)
}

func discoveryConfiguredWith(kind models.Kind, snapshot *models.Snapshot, environment *string) bool {
	if environment != nil {
		return true
	}
	if snapshot == nil {
		return false
	}
	_, ok := snapshot.Active(kind.CredentialID(), models.Now())
	return ok
}

// DiscoveryConfigured reports whether a route has an environment or active stored credential.
func DiscoveryConfigured(kind models.Kind, stateDir string, environment *string) bool {
	snapshot, err := CredentialStore(stateDir).Snapshot()
	var pointer *models.Snapshot
	if err == nil {
		pointer = &snapshot
	}
	return discoveryConfiguredWith(kind, pointer, environment)
}

// CompatibleDiscoveryKey is the in-memory key of one compatible endpoint and credential.
type CompatibleDiscoveryKey struct {
	Endpoint string
	Digest   string
}

func compatibleDiscoveryKey(endpoint string, token models.Secret) CompatibleDiscoveryKey {
	return CompatibleDiscoveryKey{Endpoint: endpoint, Digest: token.Digest()}
}

type compatibleDiscoveryState struct {
	mu       sync.Mutex
	cache    map[CompatibleDiscoveryKey]DiscoveryEntry
	running  map[CompatibleDiscoveryKey]bool
	failed   map[CompatibleDiscoveryKey]uint64
	version  uint64
	waiters  map[uint64]chan struct{}
	nextWait uint64
}

var compatibleDiscovery = compatibleDiscoveryState{
	cache:   map[CompatibleDiscoveryKey]DiscoveryEntry{},
	running: map[CompatibleDiscoveryKey]bool{},
	failed:  map[CompatibleDiscoveryKey]uint64{},
	waiters: map[uint64]chan struct{}{},
}

func compatibleFresh(entry DiscoveryEntry, at uint64) bool {
	return at < entry.FetchedAt || at-entry.FetchedAt < CompatibleDiscoveryCacheTTL
}

func compatibleFailedRecent(state *compatibleDiscoveryState, key CompatibleDiscoveryKey, at uint64) bool {
	failedAt, ok := state.failed[key]
	if !ok {
		return false
	}
	return at < failedAt || at-failedAt < compatibleFailureSeconds
}

// CompatibleDiscoveryVersion is the change counter of compatible model lists.
func CompatibleDiscoveryVersion() uint64 {
	compatibleDiscovery.mu.Lock()
	defer compatibleDiscovery.mu.Unlock()
	return compatibleDiscovery.version
}

// SubscribeCompatibleDiscovery returns the current version and a channel that
// receives one signal on the next change. The returned func releases it.
func SubscribeCompatibleDiscovery() (uint64, <-chan struct{}, func()) {
	compatibleDiscovery.mu.Lock()
	defer compatibleDiscovery.mu.Unlock()
	id := compatibleDiscovery.nextWait
	compatibleDiscovery.nextWait++
	signal := make(chan struct{}, 1)
	compatibleDiscovery.waiters[id] = signal
	return compatibleDiscovery.version, signal, func() {
		compatibleDiscovery.mu.Lock()
		delete(compatibleDiscovery.waiters, id)
		compatibleDiscovery.mu.Unlock()
	}
}

func signalCompatibleDiscovery() {
	compatibleDiscovery.version++
	for _, waiter := range compatibleDiscovery.waiters {
		select {
		case waiter <- struct{}{}:
		default:
		}
	}
}

func rememberCompatible(key CompatibleDiscoveryKey, at uint64, list []models.RemoteModel) {
	compatibleDiscovery.mu.Lock()
	defer compatibleDiscovery.mu.Unlock()
	if len(compatibleDiscovery.cache) >= DiscoveryMaxRoutes {
		clear(compatibleDiscovery.cache)
	}
	compatibleDiscovery.cache[key] = DiscoveryEntry{FetchedAt: at, Models: list}
	delete(compatibleDiscovery.failed, key)
	signalCompatibleDiscovery()
}

func compatibleLookup(kind models.Kind, stateDir, endpoint string) (compatibleLookupResult, bool) {
	var environment *string
	if name := kind.APIKeyVariable(); name != "" {
		if value, present := os.LookupEnv(name); present {
			environment = &value
		}
	}
	snapshot, snapshotErr := CredentialStore(stateDir).Snapshot()
	var snapshotPointer *models.Snapshot
	if snapshotErr == nil {
		snapshotPointer = &snapshot
	}
	token := models.NewSecret("")
	if discoveryConfiguredWith(kind, snapshotPointer, environment) {
		var err error
		token, err = discoveryCredentialWith(kind, stateDir, snapshotPointer, environment)
		if err != nil {
			return compatibleLookupResult{}, false
		}
	}
	key := compatibleDiscoveryKey(endpoint, token)
	compatibleDiscovery.mu.Lock()
	entry, hasEntry := compatibleDiscovery.cache[key]
	compatibleDiscovery.mu.Unlock()
	return compatibleLookupResult{kind: kind, stateDir: stateDir, endpoint: endpoint,
		environment: environment, snapshot: snapshotPointer, token: token, key: key,
		entry: entry, hasEntry: hasEntry}, true
}

type compatibleLookupResult struct {
	kind        models.Kind
	stateDir    string
	endpoint    string
	environment *string
	snapshot    *models.Snapshot
	token       models.Secret
	key         CompatibleDiscoveryKey
	entry       DiscoveryEntry
	hasEntry    bool
}

func (lookup *compatibleLookupResult) fetch() ([]models.RemoteModel, bool) {
	cache := LoadDiscovery(lookup.stateDir)
	report, err := listBlockingWithCredentials(lookup.kind, lookup.stateDir, lookup.snapshot,
		lookup.environment, &lookup.endpoint, &cache)
	if err != nil {
		compatibleDiscovery.mu.Lock()
		if len(compatibleDiscovery.failed) >= DiscoveryMaxRoutes {
			clear(compatibleDiscovery.failed)
		}
		compatibleDiscovery.failed[lookup.key] = models.Now()
		compatibleDiscovery.mu.Unlock()
		return nil, false
	}
	return report.Models, true
}

func planFromDiscovered(list []models.RemoteModel, modelID string) *models.ReasoningPlan {
	for _, model := range list {
		if model.ID != modelID {
			continue
		}
		if model.ReasoningEfforts == nil {
			return nil
		}
		plan := models.PlanFromDiscovery(modelID, *model.ReasoningEfforts)
		plan.Style = models.StyleChat
		return &plan
	}
	return nil
}

// CompatibleReasoningPlan obtains the plan for the exact endpoint and credential.
func CompatibleReasoningPlan(kind models.Kind, stateDir string, endpoint *string, modelID string) *models.ReasoningPlan {
	if endpoint == nil {
		return nil
	}
	lookup, ok := compatibleLookup(kind, stateDir, *endpoint)
	if !ok {
		return nil
	}
	at := models.Now()
	var list []models.RemoteModel
	if lookup.hasEntry && compatibleFresh(lookup.entry, at) {
		list = lookup.entry.Models
	} else {
		compatibleDiscovery.mu.Lock()
		failed := compatibleFailedRecent(&compatibleDiscovery, lookup.key, at)
		compatibleDiscovery.mu.Unlock()
		if failed {
			return nil
		}
		var fetched bool
		list, fetched = lookup.fetch()
		if !fetched {
			return nil
		}
	}
	return planFromDiscovered(list, modelID)
}

// CachedCompatibleReasoningPlan uses cached data only and refreshes in the background.
func CachedCompatibleReasoningPlan(kind models.Kind, stateDir string, endpoint *string, modelID string) *models.ReasoningPlan {
	if endpoint == nil {
		return nil
	}
	lookup, ok := compatibleLookup(kind, stateDir, *endpoint)
	if !ok {
		return nil
	}
	at := models.Now()
	if !lookup.hasEntry || !compatibleFresh(lookup.entry, at) {
		compatibleDiscovery.mu.Lock()
		if !compatibleFailedRecent(&compatibleDiscovery, lookup.key, at) && !compatibleDiscovery.running[lookup.key] {
			compatibleDiscovery.running[lookup.key] = true
			go func(copied compatibleLookupResult) {
				_, _ = copied.fetch()
				compatibleDiscovery.mu.Lock()
				delete(compatibleDiscovery.running, copied.key)
				compatibleDiscovery.mu.Unlock()
			}(lookup)
		}
		compatibleDiscovery.mu.Unlock()
	}
	if !lookup.hasEntry {
		return nil
	}
	return planFromDiscovered(lookup.entry.Models, modelID)
}

func reviewedReasoningPlan(kind models.Kind, modelID string) *models.ReasoningPlan {
	efforts, ok := reviewedReasoningEfforts(kind, modelID)
	if !ok {
		return nil
	}
	plan := models.PlanFromDiscovery(modelID, efforts)
	return &plan
}

// ReasoningPlanFromCache returns cached discovery metadata without network I/O.
func ReasoningPlanFromCache(kind models.Kind, stateDir, modelID string) *models.ReasoningPlan {
	if kind != models.OpenCode && kind != models.OpenCodeGo {
		return nil
	}
	cache := LoadDiscovery(stateDir)
	if entry, ok := cache.Routes[kind.CredentialID()]; ok {
		for _, model := range entry.Models {
			if model.ID != modelID {
				continue
			}
			if model.ReasoningEfforts == nil {
				return nil
			}
			if override := reviewedReasoningPlan(kind, modelID); override != nil {
				return override
			}
			plan := models.PlanFromDiscovery(modelID, *model.ReasoningEfforts)
			return &plan
		}
	}
	return reviewedReasoningPlan(kind, modelID)
}

// DiscoveryLimits returns cached provider limits when both are plausible.
func DiscoveryLimits(kind models.Kind, stateDir, modelID string) (uint, uint, bool) {
	if kind != models.OpenCode && kind != models.OpenCodeGo {
		return 0, 0, false
	}
	cache := LoadDiscovery(stateDir)
	entry, ok := cache.Routes[kind.CredentialID()]
	if !ok {
		return 0, 0, false
	}
	for _, model := range entry.Models {
		if model.ID != modelID {
			continue
		}
		if model.ContextTokens == nil || model.OutputTokens == nil {
			return 0, 0, false
		}
		context, output := *model.ContextTokens, *model.OutputTokens
		plausible := func(tokens uint) bool {
			return tokens >= models.MinLimitTokens && tokens <= models.MaxLimitTokens
		}
		if context > output && plausible(context) && plausible(output) {
			return context, output, true
		}
		return 0, 0, false
	}
	return 0, 0, false
}

func subscriptionCredentialError() error {
	return models.InvalidError(models.SubscriptionRoute)
}

// DiscoveryCredential resolves the credential for one route. Environment wins.
func DiscoveryCredential(kind models.Kind, stateDir string, environment *string) (models.Secret, error) {
	if _, compatible := kind.Endpoint(); !compatible && environment != nil {
		return models.ResolveKey(nil, environment, nil)
	}
	snapshot, err := CredentialStore(stateDir).Snapshot()
	if err != nil {
		return models.Secret{}, err
	}
	return discoveryCredentialWith(kind, stateDir, &snapshot, environment)
}

func discoveryCredentialWith(kind models.Kind, stateDir string, snapshot *models.Snapshot, environment *string) (models.Secret, error) {
	_, compatible := kind.Endpoint()
	selectedCompatible := compatible && snapshot != nil && snapshot.SelectedID(kind.CredentialID()) != ""
	if environment != nil && !selectedCompatible {
		return models.ResolveKey(nil, environment, nil)
	}
	var account models.Account
	var active bool
	if snapshot != nil {
		account, active = snapshot.Active(kind.CredentialID(), models.Now())
	}
	if !active {
		return models.ResolveKey(nil, nil, nil)
	}
	if account.Credential.APIKey != nil {
		return account.Credential.APIKey.Key, nil
	}
	if kind != models.OpenCodeGo {
		return models.Secret{}, subscriptionCredentialError()
	}
	if account.Credential.OAuth == nil {
		return models.Secret{}, models.InvalidError("OpenCode Go refresh returned the wrong credential type")
	}
	if account.Credential.OAuth.ExpiresAt > models.Now() {
		return account.Credential.OAuth.Access, nil
	}
	store := CredentialStore(stateDir)
	return refreshBlocking(store, kind, account.ID)
}

func refreshBlocking(store models.CredentialStore, kind models.Kind, accountID string) (models.Secret, error) {
	ctx := context.Background()
	if kind != models.OpenCodeGo {
		if kind == models.Claude || kind == models.Codex {
			provider, err := models.NewSubscriptionProvider(kind, "", store, "")
			if err != nil {
				return models.Secret{}, err
			}
			credential, err := provider.Credentials(ctx, accountID)
			if err != nil {
				return models.Secret{}, err
			}
			if credential.OAuth == nil {
				return models.Secret{}, models.InvalidError("OpenCode Go refresh returned the wrong credential type")
			}
			return credential.OAuth.Access, nil
		}
		return models.Secret{}, subscriptionCredentialError()
	}
	credential, err := refreshAccount(ctx, store, kind, accountID)
	if err != nil {
		return models.Secret{}, err
	}
	if credential.OAuth == nil {
		return models.Secret{}, models.InvalidError("OpenCode Go refresh returned the wrong credential type")
	}
	if credential.APIKey != nil {
		return models.Secret{}, models.InvalidError("OpenCode Go refresh returned the wrong credential type")
	}
	return credential.OAuth.Access, nil
}

// RefreshAccount refreshes one stored account under a cross-process lock.
func RefreshAccount(ctx context.Context, store models.CredentialStore, kind models.Kind, accountID string) (models.Credential, error) {
	return refreshAccount(ctx, store, kind, accountID)
}

func refreshAccount(ctx context.Context, store models.CredentialStore, kind models.Kind, accountID string) (models.Credential, error) {
	if kind != models.OpenCodeGo {
		if kind == models.Claude || kind == models.Codex {
			provider, err := models.NewSubscriptionProvider(kind, "", store, "")
			if err != nil {
				return models.Credential{}, err
			}
			return provider.Credentials(ctx, accountID)
		}
		return models.Credential{}, subscriptionCredentialError()
	}
	if ctx.Err() != nil {
		return models.Credential{}, models.ErrCancelled
	}
	provider := kind.CredentialID()
	deadline := time.Now().Add(discoveryRefreshLockTimeout)
	if _, err := store.Snapshot(); err != nil {
		return models.Credential{}, err
	}
	lockPath := strings.TrimSuffix(store.Path, filepath.Ext(store.Path)) + "." + provider + ".refresh"
	lock, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return models.Credential{}, &models.Error{Kind: models.IO, Err: err}
	}
	defer cleanup.Close(lock)
	for {
		err := syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			break
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) || !time.Now().Before(deadline) {
			return models.Credential{}, models.ProviderError("OAuth refresh lock unavailable")
		}
		select {
		case <-ctx.Done():
			return models.Credential{}, models.ErrCancelled
		case <-time.After(50 * time.Millisecond):
		}
	}
	snapshot, err := store.Snapshot()
	if err != nil {
		return models.Credential{}, err
	}
	accounts := snapshot.Accounts(provider)
	index := slices.IndexFunc(accounts, func(account models.Account) bool { return account.ID == accountID })
	if index < 0 {
		return models.Credential{}, models.InvalidError("selected account was removed; choose another account")
	}
	account := accounts[index]
	previous := account.Credential
	if previous.OAuth == nil {
		return models.Credential{}, models.InvalidError("selected account contains the wrong credential type")
	}
	if previous.OAuth.ExpiresAt > models.Now() {
		return previous, nil
	}
	flow, err := models.NewDeviceFlow(models.OpenCodeGo)
	if err != nil {
		return models.Credential{}, err
	}
	refreshContext, cancel := context.WithTimeout(ctx, discoveryRefreshTimeout)
	defer cancel()
	updated, err := flow.Refresh(refreshContext, previous)
	if err != nil {
		if refreshContext.Err() == context.DeadlineExceeded {
			return models.Credential{}, models.ProviderError("OpenCode Go token refresh timed out")
		}
		if ctx.Err() != nil {
			return models.Credential{}, models.ErrCancelled
		}
		return models.Credential{}, err
	}
	return store.ReplaceRefreshed(provider, account.ID, previous.Identity(), updated)
}

func discoveryReport(route string, fromCache bool, list []models.RemoteModel, fetched uint64) DiscoveryReport {
	at := fetched
	return DiscoveryReport{Route: route, FromCache: fromCache, Models: list, FetchedAt: &at}
}

func listDiscoveryInner(ctx context.Context, kind models.Kind, stateDir string, token models.Secret,
	endpoint *string, refresh bool, cache *DiscoveryCache) (DiscoveryReport, error) {
	if !models.PublishesModelList(kind) {
		return DiscoveryReport{}, models.InvalidError(models.NoModelList)
	}
	_, compatible := kind.Endpoint()
	route := kind.CredentialID()
	at := models.Now()
	if !compatible && !refresh {
		if entry, ok := cache.Routes[route]; ok && discoveryFresh(entry, at) {
			return discoveryReport(route, true, entry.Models, entry.FetchedAt), nil
		}
	}
	if compatible && !refresh && endpoint != nil {
		key := compatibleDiscoveryKey(*endpoint, token)
		compatibleDiscovery.mu.Lock()
		entry, ok := compatibleDiscovery.cache[key]
		compatibleDiscovery.mu.Unlock()
		if ok && compatibleFresh(entry, at) {
			return discoveryReport(route, true, entry.Models, entry.FetchedAt), nil
		}
	}
	target := ""
	if endpoint != nil {
		target = *endpoint
	}
	list, err := models.FetchModels(ctx, kind, token, target)
	if err != nil {
		return DiscoveryReport{}, err
	}
	if compatible {
		if endpoint != nil {
			rememberCompatible(compatibleDiscoveryKey(*endpoint, token), at, list)
		}
		return discoveryReport(route, false, list, at), nil
	}
	if len(cache.Routes) >= DiscoveryMaxRoutes {
		if _, present := cache.Routes[route]; !present {
			return DiscoveryReport{}, models.InvalidError("model cache has reached its route limit")
		}
	}
	cache.Routes[route] = DiscoveryEntry{FetchedAt: at, Models: list}
	if err := saveDiscovery(stateDir, cache); err != nil {
		return DiscoveryReport{}, err
	}
	return discoveryReport(route, false, list, at), nil
}

// ListDiscoveredModels lists discovered identities for one route.
func ListDiscoveredModels(ctx context.Context, kind models.Kind, stateDir string, token *models.Secret,
	endpoint *string, refresh bool) (DiscoveryReport, error) {
	cache := LoadDiscovery(stateDir)
	resolved := models.NewSecret("")
	if token != nil {
		resolved = *token
	}
	report, err := listDiscoveryInner(ctx, kind, stateDir, resolved, endpoint, refresh, &cache)
	if err != nil {
		return DiscoveryReport{}, err
	}
	return report, nil
}

func listBlockingWithCredentials(kind models.Kind, stateDir string, credentials *models.Snapshot,
	environment *string, endpoint *string, cache *DiscoveryCache) (DiscoveryReport, error) {
	_, compatible := kind.Endpoint()
	route := kind.CredentialID()
	at := models.Now()
	if !compatible {
		if entry, ok := cache.Routes[route]; ok && discoveryFresh(entry, at) {
			return discoveryReport(route, true, entry.Models, entry.FetchedAt), nil
		}
	}
	var token models.Secret
	if compatible && !discoveryConfiguredWith(kind, credentials, environment) {
		token = models.NewSecret("")
	} else {
		var err error
		token, err = discoveryCredentialWith(kind, stateDir, credentials, environment)
		if err != nil {
			return DiscoveryReport{}, err
		}
	}
	report, err := listDiscoveryInner(context.Background(), kind, stateDir, token, endpoint, false, cache)
	if err != nil {
		return DiscoveryReport{}, err
	}
	return report, nil
}

// ListDiscoveredModelsBlocking uses a fresh cache or authorizes one bounded fetch.
func ListDiscoveredModelsBlocking(kind models.Kind, stateDir string, environment *string,
	endpoint *string, refresh bool) (DiscoveryReport, error) {
	cache := LoadDiscovery(stateDir)
	route := kind.CredentialID()
	_, compatible := kind.Endpoint()
	if !compatible && !refresh {
		if entry, ok := cache.Routes[route]; ok && discoveryFresh(entry, models.Now()) {
			return discoveryReport(route, true, entry.Models, entry.FetchedAt), nil
		}
	}
	snapshot, err := CredentialStore(stateDir).Snapshot()
	if err != nil {
		return DiscoveryReport{}, err
	}
	if refresh {
		// A forced refresh resolves the credential and ignores fresh entries.
		if compatible && !discoveryConfiguredWith(kind, &snapshot, environment) {
			report, listErr := listDiscoveryInner(context.Background(), kind, stateDir, models.NewSecret(""), endpoint, true, &cache)
			return report, listErr
		}
		token, credentialErr := discoveryCredentialWith(kind, stateDir, &snapshot, environment)
		if credentialErr != nil {
			return DiscoveryReport{}, credentialErr
		}
		return listDiscoveryInner(context.Background(), kind, stateDir, token, endpoint, true, &cache)
	}
	return listBlockingWithCredentials(kind, stateDir, &snapshot, environment, endpoint, &cache)
}

// SelectDiscovered accepts an identity only when it is in the report.
func SelectDiscovered(report *DiscoveryReport, id string) (string, error) {
	for _, model := range report.Models {
		if model.ID == id {
			return model.ID, nil
		}
	}
	return "", models.InvalidError("model identity is not in the discovered list for this route")
}
