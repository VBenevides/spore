package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

func (a *Application) toolPolicyFor(config *Config, guard *policy.Guard) policy.ToolPolicy {
	current := policy.NewToolPolicy(config.Mode, config.EffectiveTools()...).
		WithPlanRoots(planRoots(config)...).
		WithProfile(policy.OpenProfile(config.StateDir))
	// An unspecified policy falls back to per-tool approvals. Keep YOLO
	// explicit so both the guard and that fallback honor the user's choice.
	if config.Yolo && !a.readOnlyHost {
		current = current.WithGuard(policy.PermissionYolo, nil)
	} else if guard != nil {
		current = current.WithGuard(policy.PermissionGuarded, guard)
	}
	return current
}

// ExecAgent returns an independent command runner with the live policy and
// sandbox. It shares no conversation state.
func (a *Application) ExecAgent() *agent.Agent {
	a.mu.RLock()
	defer a.mu.RUnlock()
	return a.agent.ExecHandle()
}

// SettingsSnapshot reads the trusted settings inventory.
func (a *Application) SettingsSnapshot() (protocol.SettingsSnapshot, error) {
	a.mu.RLock()
	config := a.config
	a.mu.RUnlock()
	store := NewSettingsStore(filepath.Join(config.StateDir, "settings.json"))
	return store.Snapshot(&config)
}

// ApplySettings persists and applies a trusted settings update.
func (a *Application) ApplySettings(update protocol.SettingsUpdate) (uint64, error) {
	revision, err := a.SaveSettings(update)
	if err != nil {
		return 0, err
	}
	return revision, a.ApplySavedSettings(update)
}

// SaveSettings persists an update and leaves the live session unchanged.
func (a *Application) SaveSettings(update protocol.SettingsUpdate) (uint64, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	// An invalid backend selection must not reach the saved configuration.
	if _, ok := update.Changes["agent_backend"]; ok {
		if err := ValidateConfigUpdate(&a.config, update); err != nil {
			return 0, err
		}
	}
	saved, err := NewSettingsStore(filepath.Join(a.config.StateDir, "settings.json")).Apply(update)
	if err != nil {
		return 0, err
	}
	return saved.Revision, nil
}

// ApplySavedSettings applies a saved update to the live session. While a turn
// runs, only the configuration changes: the tool policy of the turn stays.
func (a *Application) ApplySavedSettings(update protocol.SettingsUpdate) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	next, err := updatedSettingsConfig(&a.config, update)
	if err != nil {
		return err
	}
	if _, ok := update.Changes["approval_policy"]; ok {
		// Read the file, not the change. A later /approval-policy must win over
		// a save that waited for the turn to end.
		a.approvalMode = LoadApprovalMode(a.config.StateDir)
	}
	a.config = next
	if a.reservedTurn == "" {
		effective := a.approvalMode
		if a.readOnlyHost {
			effective = policy.ApprovalStrict
		}
		a.guard.SetApprovalPolicy(effective)
		a.agent.SetPolicy(a.toolPolicyFor(&a.config, a.guard))
		// A mode or route change must not reach a running turn.
		return a.applyLiveLocked(update.Changes)
	}
	return nil
}

// applyLiveLocked applies the settings that need no restart and that live
// outside the configuration.
func (a *Application) applyLiveLocked(changes map[string]jsontext.Value) error {
	for key := range changes {
		if strings.HasPrefix(key, "compact_") {
			a.context.UpdateCompaction(int(a.config.CompactReserveTokens), int(a.config.CompactThresholdPct),
				int(a.config.CompactAfterTokens), int(a.config.CompactKeepRecent))
			a.context.UpdateSummaryTokens(int(a.config.CompactSummaryTokens))
			break
		}
	}
	if _, ok := changes["mode"]; ok {
		a.setModeLocked(a.config.Mode)
	}
	if _, ok := changes["job_budget_ms"]; ok {
		storeJobBudget(a.jobBudget, a.config.JobBudgetMS)
	}
	if value, ok := changes["pinned_model"]; ok && value.Kind() == 'n' {
		return a.unpinLocked()
	}
	for key := range changes {
		if strings.HasPrefix(key, "default_models.") || key == "provider" || key == "fallback" {
			return a.adoptDefaultLocked()
		}
	}
	return nil
}

// adoptDefaultLocked gives a session without a usable provider the best saved
// default. It does not wait for the restart, which a running job can delay.
func (a *Application) adoptDefaultLocked() error {
	if a.config.Script != nil || a.config.PinnedModel != nil {
		return nil
	}
	if kind := a.config.Provider; kind != nil {
		var environment *string
		if value, present := os.LookupEnv(kind.APIKeyVariable()); present {
			environment = &value
		}
		if DiscoveryConfigured(*kind, a.config.StateDir, environment) {
			return nil
		}
	}
	defaults := a.config.EffectiveDefaultModels()
	routes := defaults.Routes()
	if len(routes) == 0 {
		return nil
	}
	chosen := routes[0].Route
	for _, item := range routes {
		if routeAvailable(item.Route.Provider, a.config.StateDir) {
			chosen = item.Route
			break
		}
	}
	return a.followRouteLocked(*chosen)
}

// unpinLocked records a cleared pin, so that a resume does not restore it, and
// moves to the first default route that can serve.
func (a *Application) unpinLocked() error {
	a.config.PinnedModel = nil
	if err := a.session.Append(mustJSON(map[string]any{
		"type": "model", "provider": a.config.Provider, "model": a.config.ModelID(),
		"thinking": a.config.ReasoningEffort, "pinned": false,
	})); err != nil {
		return err
	}
	if a.config.Script != nil {
		return nil
	}
	defaults := a.config.EffectiveDefaultModels()
	for _, item := range defaults.Routes() {
		if routeAvailable(item.Route.Provider, a.config.StateDir) {
			if a.servesLocked(*item.Route) {
				return nil
			}
			return a.followRouteLocked(*item.Route)
		}
	}
	return nil
}

func storeJobBudget(target *atomic.Uint64, budget *uint64) {
	value := uint64(0)
	if budget != nil {
		value = *budget
	}
	target.Store(value)
}

// SaveApprovalMode saves the policy the user chose. A saved permission_mode
// preset would override it at the next launch, so the preset is removed too.
func SaveApprovalMode(stateDir string, mode policy.ApprovalMode) error {
	if err := WriteApprovalMode(stateDir, mode); err != nil {
		return err
	}
	return NewSettingsStore(filepath.Join(stateDir, "settings.json")).ForgetPermissionMode()
}

// SetModeLive switches the tool policy of a running turn. SetMode records the
// switch after the turn.
func (a *Application) SetModeLive(value string) error {
	mode, ok := policy.ParseMode(value)
	if !ok {
		return errors.New("mode must be plan or exec")
	}
	if a.readOnlyHost && mode == policy.ModeExec {
		return errors.New("read-only host inspection does not permit EXEC mode")
	}
	a.agent.SetPolicy(a.agent.Policy().WithMode(mode))
	return nil
}

// SetApprovalPolicyLive saves a policy during a turn. Only a stricter policy
// reaches the running guard; it reports whether that happened.
func (a *Application) SetApprovalPolicyLive(value string) (bool, error) {
	mode, ok := policy.ParseApprovalMode(value)
	if !ok {
		return false, errors.New("approval policy must be off, lax, or strict")
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if err := SaveApprovalMode(a.config.StateDir, mode); err != nil {
		return false, err
	}
	rank := map[policy.ApprovalMode]int{policy.ApprovalOff: 0, policy.ApprovalLax: 1, policy.ApprovalStrict: 2}
	current := a.guard.ApprovalPolicy()
	if a.readOnlyHost || current == policy.ApprovalOff || rank[mode] <= rank[current] {
		return false, nil
	}
	a.guard.SetApprovalPolicy(mode)
	return true, nil
}

// SetMode changes PLAN/EXEC without restarting the session.
func (a *Application) SetMode(value string) error {
	mode, ok := policy.ParseMode(value)
	if !ok {
		return errors.New("mode must be plan or exec")
	}
	if a.readOnlyHost && mode == policy.ModeExec {
		return errors.New("read-only host inspection does not permit EXEC mode")
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	a.setModeLocked(mode)
	// A read-only host forces its own mode, so it saves nothing.
	if a.readOnlyHost {
		return nil
	}
	return a.persistSettingLocked("mode", mustJSON(string(mode)))
}

func (a *Application) setModeLocked(mode policy.Mode) {
	// A session switch restores the mode that the user chose last.
	a.config.Mode, a.defaultMode = mode, mode
	a.agent.SetPolicy(a.toolPolicyFor(&a.config, a.guard))
	if a.delegation != nil {
		a.delegation.SetMode(mode)
	}
	// The mode belongs to the session. A failed write only loses the restore.
	if !a.readOnlyHost {
		_ = a.session.Append(mustJSON(map[string]any{"type": "mode", "mode": string(mode)}))
	}
}

// SetApprovalPolicy stores the approval policy. A nil mode selects strict.
func (a *Application) SetApprovalPolicy(value *string) error {
	mode := policy.ApprovalStrict
	if value != nil {
		parsed, ok := policy.ParseApprovalMode(*value)
		if !ok {
			return errors.New("approval policy must be off, lax, or strict")
		}
		mode = parsed
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if err := SaveApprovalMode(a.config.StateDir, mode); err != nil {
		return err
	}
	a.approvalMode = mode
	effective := mode
	if a.readOnlyHost {
		effective = policy.ApprovalStrict
	}
	a.guard.SetApprovalPolicy(effective)
	a.agent.SetApprovals(a.approvals)
	return nil
}

// SetYolo persists and applies the current session's YOLO choice.
func (a *Application) SetYolo(on *bool) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	enable := a.config.Yolo
	if on != nil {
		enable = *on
	} else {
		enable = !enable
	}
	if enable && a.readOnlyHost {
		return errors.New("read-only host inspection does not permit YOLO mode")
	}
	if err := saveSessionYolo(a.config.StateDir, a.sessionID, enable); err != nil {
		return err
	}
	if a.config.Yolo == enable {
		return nil
	}
	if enable {
		a.config.Yolo = true
		a.config.Mode = policy.ModeExec
		a.config.Profile = nil
		a.guard.SetApprovalPolicy(policy.ApprovalOff)
		a.agent.SetPolicy(a.toolPolicyFor(&a.config, nil))
	} else {
		a.config.Yolo = false
		a.guard.SetApprovalPolicy(a.approvalMode)
		a.agent.SetPolicy(a.toolPolicyFor(&a.config, a.guard))
	}
	return nil
}

// SetADHD changes presentation rules for subsequent turns.
func (a *Application) SetADHD(enabled bool) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.config.ADHD = enabled
	return a.persistSettingLocked("adhd", mustJSON(enabled))
}

// ModelCatalogStatus reports stored catalog sources and optionally refreshes.
func ModelCatalogStatus(ctx context.Context, stateDir string, refresh bool) (map[string]any, error) {
	var refreshed any
	if refresh {
		outcome := RefreshModelCatalog(ctx, stateDir, ModelCatalogBaseURL(), configuredCatalogSources(stateDir), true)
		refreshed = outcome
	}
	store := loadCatalogStore(stateDir)
	sources := []map[string]any{}
	for _, id := range sortedKeys(store.Sources) {
		source := store.Sources[id]
		entries := []map[string]any{}
		for _, model := range source.Models {
			entries = append(entries, map[string]any{"route": ProviderName(model.Provider), "id": model.ID})
		}
		sources = append(sources, map[string]any{"source": id, "checked_at": source.CheckedAt, "models": entries})
	}
	return map[string]any{
		"refresh_interval_seconds": ModelCatalogRefreshInterval,
		"sources":                  sources,
		"refreshed":                refreshed,
	}, nil
}

func sortedKeys[V any](values map[string]V) []string {
	keys := make([]string, 0, len(values))
	for key := range values {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}
