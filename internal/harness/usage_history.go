// Bounded local interaction history for the account dashboard.
package harness

import (
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	usageLockWait      = 2 * time.Second
	usageVersion       = 1
	usageFileName      = "usage-history.json"
	usageLockName      = "usage-history.lock"
	usageMaxBytes      = 1024 * 1024
	usageMaxEntries    = 4096
	usageRetentionSecs = 90 * 24 * 60 * 60
	usageWeekSecs      = 7 * 24 * 60 * 60
	usageMonthSecs     = 30 * 24 * 60 * 60
	usageMaxProvider   = 64
	usageMaxAccount    = 128
)

type usageStore struct {
	Version uint32       `json:"version" wire:"default"`
	Entries []usageEntry `json:"entries" wire:"default"`
}

type usageEntry struct {
	At           uint64  `json:"at"`
	Provider     string  `json:"provider"`
	Account      *string `json:"account,omitzero"`
	InputTokens  uint64  `json:"input_tokens"`
	OutputTokens uint64  `json:"output_tokens"`
}

// UsageHistory is the history file in one state directory.
type UsageHistory struct {
	path string
	lock string
}

// NewUsageHistory returns the history of a state directory.
func NewUsageHistory(stateDir string) *UsageHistory {
	return &UsageHistory{path: filepath.Join(stateDir, usageFileName), lock: filepath.Join(stateDir, usageLockName)}
}

func normalizeUsageIdentity(value string, limit int) (string, error) {
	value = strings.TrimSpace(value)
	if value == "" || len(value) > limit || hasControl(value) {
		return "", errors.New("invalid usage identity")
	}
	return value, nil
}

// Record appends one completed interaction. Invalid identities and an
// unavailable lock are reported to the caller, while zero usage is ignored.
func (h *UsageHistory) Record(at uint64, provider string, account *string, inputTokens, outputTokens uint64) error {
	if inputTokens == 0 && outputTokens == 0 {
		return nil
	}
	normalizedProvider, err := normalizeUsageIdentity(provider, usageMaxProvider)
	if err != nil {
		return err
	}
	var normalizedAccount *string
	if account != nil {
		value, err := normalizeUsageIdentity(*account, usageMaxAccount)
		if err != nil {
			return err
		}
		normalizedAccount = &value
	}
	lock, ok, err := h.tryLock()
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if !ok {
		return nil
	}
	defer func() {
		_ = syscall.Flock(int(lock.Fd()), syscall.LOCK_UN)
		cleanup.Close(lock)
	}()
	store := h.load()
	store.Entries = append(store.Entries, usageEntry{at, normalizedProvider, normalizedAccount, inputTokens, outputTokens})
	reference := at
	for _, entry := range store.Entries {
		if entry.At > reference {
			reference = entry.At
		}
	}
	kept := store.Entries[:0]
	for _, entry := range store.Entries {
		if entry.At > 0 && saturatingAdd(entry.At, usageRetentionSecs) > reference {
			kept = append(kept, entry)
		}
	}
	store.Entries = kept
	if len(store.Entries) > usageMaxEntries {
		store.Entries = store.Entries[len(store.Entries)-usageMaxEntries:]
	}
	store.Version = usageVersion
	bytes, err := json.Marshal(store, json.Deterministic(true))
	if err != nil {
		return err
	}
	if len(bytes) > usageMaxBytes {
		for len(store.Entries) > 0 {
			store.Entries = store.Entries[1:]
			bytes, err = json.Marshal(store, json.Deterministic(true))
			if err != nil {
				return err
			}
			if len(bytes) <= usageMaxBytes {
				return h.writeAtomic(bytes)
			}
		}
		return nil
	}
	return h.writeAtomic(bytes)
}

// Summary aggregates one route and account pair.
func (h *UsageHistory) Summary(provider string, account *string, now uint64) protocol.LocalUsage {
	var local protocol.LocalUsage
	for _, entry := range h.load().Entries {
		if entry.Provider != provider {
			continue
		}
		if (entry.Account == nil) != (account == nil) || entry.Account != nil && *entry.Account != *account {
			continue
		}
		age := uint64(0)
		if now > entry.At {
			age = now - entry.At
		}
		if entry.At == 0 || age > usageMonthSecs {
			continue
		}
		addUsageStats(&local.ThirtyDays, entry)
		if age <= usageWeekSecs {
			addUsageStats(&local.SevenDays, entry)
		}
	}
	return local
}

// UsageIdentity is the route/account key of a local usage summary.
type UsageIdentity struct {
	Provider   string
	Account    string
	HasAccount bool
}

// Summaries aggregates every route and account.
func (h *UsageHistory) Summaries(now uint64) map[UsageIdentity]protocol.LocalUsage {
	grouped := map[UsageIdentity]protocol.LocalUsage{}
	for _, entry := range h.load().Entries {
		age := uint64(0)
		if now > entry.At {
			age = now - entry.At
		}
		if entry.At == 0 || age > usageMonthSecs {
			continue
		}
		key := UsageIdentity{Provider: entry.Provider}
		if entry.Account != nil {
			key.Account, key.HasAccount = *entry.Account, true
		}
		local := grouped[key]
		if age <= usageWeekSecs {
			addUsageStats(&local.SevenDays, entry)
		}
		addUsageStats(&local.ThirtyDays, entry)
		grouped[key] = local
	}
	return grouped
}

func addUsageStats(stats *protocol.UsageStats, entry usageEntry) {
	stats.Interactions = saturatingAdd(stats.Interactions, 1)
	stats.InputTokens = saturatingAdd(stats.InputTokens, entry.InputTokens)
	stats.OutputTokens = saturatingAdd(stats.OutputTokens, entry.OutputTokens)
}

func saturatingAdd(a, b uint64) uint64 {
	sum := a + b
	if sum < a {
		return ^uint64(0)
	}
	return sum
}

func (h *UsageHistory) load() usageStore {
	info, err := os.Stat(h.path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > usageMaxBytes {
		return usageStore{}
	}
	bytes, err := os.ReadFile(h.path)
	if err != nil {
		return usageStore{}
	}
	var store usageStore
	if json.Unmarshal(bytes, &store, json.RejectUnknownMembers(true)) != nil || store.Version != usageVersion {
		return usageStore{}
	}
	entries := make([]usageEntry, 0, min(len(store.Entries), usageMaxEntries))
	for _, entry := range store.Entries {
		if len(entries) >= usageMaxEntries {
			break
		}
		if entry.At == 0 || entry.Provider == "" || len(entry.Provider) > usageMaxProvider {
			continue
		}
		if entry.Account != nil && len(*entry.Account) > usageMaxAccount {
			continue
		}
		entries = append(entries, entry)
	}
	return usageStore{Version: usageVersion, Entries: entries}
}

func (h *UsageHistory) tryLock() (*os.File, bool, error) {
	file, err := os.OpenFile(h.lock, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, false, err
	}
	deadline := time.Now().Add(usageLockWait)
	for {
		err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return file, true, nil
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) {
			cleanup.Close(file)
			return nil, false, nil
		}
		if !time.Now().Before(deadline) {
			cleanup.Close(file)
			return nil, false, nil
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func (h *UsageHistory) writeAtomic(bytes []byte) error {
	directory := filepath.Dir(h.path)
	if err := os.MkdirAll(directory, 0o777); err != nil {
		return err
	}
	temporary := strings.TrimSuffix(h.path, filepath.Ext(h.path)) + ".tmp"
	file, err := os.OpenFile(temporary, os.O_WRONLY|os.O_CREATE|os.O_TRUNC|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	if _, err = file.Write(bytes); err != nil {
		cleanup.Close(file)
		return err
	}
	if err = file.Sync(); err != nil {
		cleanup.Close(file)
		return err
	}
	if err = file.Close(); err != nil {
		return err
	}
	return os.Rename(temporary, h.path)
}
