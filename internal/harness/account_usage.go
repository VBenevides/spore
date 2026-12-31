package harness

import (
	"context"
	"errors"
	"maps"
	"slices"
	"strconv"
	"sync"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// quotaDeadline bounds the whole quota lookup of one dashboard.
const quotaDeadline = 7 * time.Second

type accountKey struct{ pool, id string }

// AccountUsage lists every account with its quota windows and local history.
// A failed or slow quota lookup becomes the error text of its account. It does
// not borrow the application, so it can run beside a turn.
func AccountUsage(ctx context.Context, stateDir string) ([]protocol.UsageAccount, error) {
	store := CredentialStore(stateDir)
	before, err := store.Snapshot()
	if err != nil {
		return nil, err
	}
	local := NewUsageHistory(stateDir).Summaries(models.Now())
	quotas, failures := fetchQuotas(ctx, store, before)
	// The lookup can take seconds. Read the accounts again, so that a logout or
	// a selection during the wait is shown.
	snapshot, err := store.Snapshot()
	if err != nil {
		return nil, err
	}
	now := models.Now()
	groups := snapshot.AllInfos()
	accounts := []protocol.UsageAccount{}
	for _, pool := range slices.Sorted(maps.Keys(groups)) {
		active, _ := snapshot.Active(pool, now)
		for _, info := range groups[pool] {
			key := accountKey{pool, info.ID}
			quota := quotas[key]
			windows := []*models.QuotaWindow{quota.FiveHour, quota.Weekly, quota.Monthly}
			recordQuota(store, key, windows, quota.FiveHour, now)
			status := protocol.AccountOK
			switch info.State {
			case models.HealthQuota:
				status = protocol.AccountQuotaExhausted
			case models.HealthError:
				status = protocol.AccountError
			default:
				// An exhausted window is a quota state before any refused request.
				if slices.ContainsFunc(windows, func(w *models.QuotaWindow) bool { return w != nil && w.RemainingPercent == 0 }) {
					status = protocol.AccountQuotaExhausted
				}
			}
			row := protocol.UsageAccount{
				Provider: accountRoute(pool), AccountID: info.ID, Label: info.Label, Kind: info.Kind,
				Active: info.ID == active.ID, Status: status, CooldownUntil: info.CooldownUntil,
				ExpiresAt: info.ExpiresAt, Local: local[UsageIdentity{pool, info.ID, true}],
				Quota: protocol.AccountQuota{FiveHour: protocolWindow(quota.FiveHour),
					Weekly: protocolWindow(quota.Weekly), Monthly: protocolWindow(quota.Monthly)},
			}
			if info.LastUsedAt > 0 {
				used := info.LastUsedAt
				row.LastUsedAt = &used
			}
			if text, failed := failures[key]; failed {
				row.QuotaError = &text
			}
			accounts = append(accounts, row)
		}
	}
	return accounts, nil
}

func protocolWindow(window *models.QuotaWindow) *protocol.QuotaWindow {
	if window == nil {
		return nil
	}
	return &protocol.QuotaWindow{RemainingPercent: window.RemainingPercent, ResetsAt: window.ResetsAt}
}

func fetchQuotas(ctx context.Context, store models.CredentialStore, snapshot models.Snapshot) (map[accountKey]models.AccountQuota, map[accountKey]string) {
	ctx, cancel := context.WithTimeout(ctx, quotaDeadline)
	defer cancel()
	quotas, failures := map[accountKey]models.AccountQuota{}, map[accountKey]string{}
	client := models.NewQuotaClient()
	var lock sync.Mutex
	var group sync.WaitGroup
	for pool := range snapshot.AllInfos() {
		kind, ok := models.ParseKind(accountRoute(pool))
		if !ok {
			continue
		}
		for _, account := range snapshot.Accounts(pool) {
			group.Go(func() {
				credential := account.Credential
				// An expired token returns no quota. Refresh it as a model call would.
				if credential.OAuth != nil && credential.OAuth.ExpiresAt <= models.Now() {
					if refreshed, err := refreshAccount(ctx, store, kind, account.ID); err == nil {
						credential = refreshed
					}
				}
				if _, known := credential.Email(); account.Label == nil && !known {
					if email, found := client.ProfileEmail(ctx, kind, credential); found {
						_ = store.LabelIfEmpty(pool, account.ID, email)
					}
				}
				quota, err := client.Fetch(ctx, kind, credential)
				lock.Lock()
				defer lock.Unlock()
				if err != nil {
					failures[accountKey{pool, account.ID}] = quotaErrorText(err)
					return
				}
				quotas[accountKey{pool, account.ID}] = quota
			})
		}
	}
	group.Wait()
	return quotas, failures
}

func quotaErrorText(err error) string {
	var status models.QuotaStatusError
	switch {
	case errors.As(err, &status) && status == 429:
		return "rate limited"
	case errors.As(err, &status):
		return "HTTP " + strconv.Itoa(int(status))
	case errors.Is(err, models.ErrQuotaNetwork):
		return "network error"
	case errors.Is(err, models.ErrQuotaInvalid):
		return "invalid response"
	}
	return "timed out"
}

// recordQuota feeds fresh provider quota back to account selection, so a nearly
// exhausted account yields to another one of the same provider.
func recordQuota(store models.CredentialStore, key accountKey, windows []*models.QuotaWindow, fiveHour *models.QuotaWindow, now uint64) {
	var remaining uint8
	var reset uint64
	seen := false
	for _, window := range windows {
		if window == nil {
			continue
		}
		if !seen || window.RemainingPercent < remaining {
			remaining, seen = window.RemainingPercent, true
		}
		if window.RemainingPercent == 0 && window.ResetsAt > now {
			reset = max(reset, window.ResetsAt)
		}
	}
	if seen {
		_ = store.RecordRemaining(key.pool, key.id, remaining, reset, now)
	}
	if fiveHour != nil {
		_ = store.RecordFiveHour(key.pool, key.id, fiveHour.RemainingPercent, now)
	}
}
