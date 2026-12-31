package models

// Private credential store with stable account identities.

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

// Store limits.
const (
	StoreVersion   = 2
	MaxAccounts    = 8
	MaxDetailChars = 64
	// QuotaCooldownSeconds bounds the wait after a quota rejection.
	QuotaCooldownSeconds = 900
	// LastUsedGranularity is the least time between saved last-used updates.
	LastUsedGranularity = 60
	// Provider quota older than this is ignored.
	RemainingFreshSeconds = 1800
	// A reset further away is unknown, so one bad report cannot block a route.
	MaxResetSeconds = 32 * 24 * 60 * 60
	// An account at or below this remaining percent yields to a sibling.
	FiveHourSwitchPercent = 5
	maxStoreBytes         = 1 << 20
)

// Now is the UTC time in seconds. Health records and refreshes use it.
func Now() uint64 { return uint64(max(time.Now().Unix(), 0)) }

// APIKeyCredential is a key.
type APIKeyCredential struct {
	Key Secret `json:"key"`
}

// OAuthCredential is a subscription or device login.
type OAuthCredential struct {
	Access    Secret  `json:"access"`
	Refresh   Secret  `json:"refresh"`
	ExpiresAt uint64  `json:"expires_at"`
	AccountID *string `json:"account_id"`
	OrgID     *string `json:"org_id"`
}

// Credential holds exactly one of its members.
type Credential struct {
	APIKey *APIKeyCredential
	OAuth  *OAuthCredential
}

// NewAPIKey returns a key credential.
func NewAPIKey(key string) Credential {
	return Credential{APIKey: &APIKeyCredential{NewSecret(key)}}
}

// Secret is not a struct member of the JSON form, so both forms are explicit.
type (
	taggedKey struct {
		protocol.Closed
		Type string `json:"type"`
		Key  string `json:"key"`
	}
	taggedOAuth struct {
		protocol.Closed
		Type      string  `json:"type"`
		Access    string  `json:"access"`
		Refresh   string  `json:"refresh"`
		ExpiresAt uint64  `json:"expires_at"`
		AccountID *string `json:"account_id"`
		OrgID     *string `json:"org_id"`
	}
)

var errCredential = errors.New("invalid credential")

// MarshalJSON writes the stored form.
func (c Credential) MarshalJSON() ([]byte, error) {
	switch {
	case c.OAuth != nil:
		o := c.OAuth
		return json.Marshal(taggedOAuth{Type: "o_auth", Access: o.Access.Expose(), Refresh: o.Refresh.Expose(),
			ExpiresAt: o.ExpiresAt, AccountID: o.AccountID, OrgID: o.OrgID})
	case c.APIKey != nil:
		return json.Marshal(taggedKey{Type: "api_key", Key: c.APIKey.Key.Expose()})
	}
	return nil, errCredential
}

// UnmarshalJSON reads the stored form and rejects unknown members.
func (c *Credential) UnmarshalJSON(data []byte) error {
	var tag struct {
		Type string `json:"type"`
	}
	if err := json.Unmarshal(data, &tag); err != nil {
		return err
	}
	switch tag.Type {
	case "api_key":
		var v taggedKey
		if err := protocol.Decode(data, &v); err != nil {
			return err
		}
		*c = NewAPIKey(v.Key)
	case "o_auth":
		var v taggedOAuth
		if err := protocol.Decode(data, &v); err != nil {
			return err
		}
		*c = Credential{OAuth: &OAuthCredential{NewSecret(v.Access), NewSecret(v.Refresh), v.ExpiresAt, v.AccountID, v.OrgID}}
	default:
		return errCredential
	}
	return nil
}

// token is the secret that authorizes a request.
func (c Credential) token() string {
	switch {
	case c.OAuth != nil:
		return c.OAuth.Access.Expose()
	case c.APIKey != nil:
		return c.APIKey.Key.Expose()
	}
	return ""
}

// Identity is a non-secret value that binds a refresh write to one credential.
func (c Credential) Identity() string {
	if c.OAuth != nil {
		return "oauth:" + c.OAuth.Refresh.Digest()
	}
	if c.APIKey != nil {
		return "api-key:" + c.APIKey.Key.Digest()
	}
	return ""
}

// Email is the address in a Codex access token. The token is only decoded,
// never validated.
func (c Credential) Email() (string, bool) {
	if c.OAuth == nil {
		return "", false
	}
	parts := strings.Split(c.OAuth.Access.Expose(), ".")
	if len(parts) < 2 || strings.ContainsAny(parts[1], "\r\n") {
		return "", false
	}
	data, err := base64.RawURLEncoding.Strict().DecodeString(parts[1])
	if err != nil {
		return "", false
	}
	claims, err := parseValue(data)
	if err != nil {
		return "", false
	}
	email, ok := claims.get("https://api.openai.com/profile", "email").str()
	if !ok {
		email, ok = claims.get("email").str()
	}
	return email, ok && ValidEmail(email)
}

// HealthState is the last known state of an account.
type HealthState uint8

// Health states.
const (
	HealthOK HealthState = iota
	HealthQuota
	HealthError
)

var healthNames = []string{"ok", "quota", "error"}

// MarshalText writes the stored name.
func (h HealthState) MarshalText() ([]byte, error) { return []byte(healthNames[h]), nil }

// UnmarshalText reads the stored name.
func (h *HealthState) UnmarshalText(text []byte) error {
	index := slices.Index(healthNames, string(text))
	if index < 0 {
		return errors.New("unknown health state")
	}
	*h = HealthState(index)
	return nil
}

// Health is bounded account health. It holds fixed labels, never provider text.
// Unknown members are ignored, so a newer build can add one.
type Health struct {
	State         HealthState `json:"state" wire:"default"`
	CheckedAt     uint64      `json:"checked_at" wire:"default"`
	CooldownUntil uint64      `json:"cooldown_until" wire:"default"`
	// RemainingPercent is the lowest reported window.
	RemainingPercent *uint8 `json:"remaining_percent"`
	// FiveHourPercent is nil when the 5h window was never reported.
	FiveHourPercent *uint8 `json:"five_hour_percent"`
	FiveHourAt      uint64 `json:"five_hour_at" wire:"default"`
	// ResetAt is when an exhausted window resets. Zero is unknown.
	ResetAt uint64  `json:"reset_at" wire:"default"`
	Detail  *string `json:"detail"`
}

// QuotaHealth is the health after a quota rejection.
func QuotaHealth(detail string, at uint64, remaining *uint8) Health {
	if remaining != nil {
		percent := min(*remaining, 100)
		remaining = &percent
	}
	return Health{State: HealthQuota, CheckedAt: at, CooldownUntil: addSaturated(at, QuotaCooldownSeconds),
		RemainingPercent: remaining, Detail: &detail}
}

// ErrorHealth is the health after a failure.
func ErrorHealth(detail string, at uint64) Health {
	return Health{State: HealthError, CheckedAt: at, CooldownUntil: addSaturated(at, 60), Detail: &detail}
}

// OKHealth is a healthy account.
func OKHealth(at uint64) Health { return Health{CheckedAt: at} }

func since(at, then uint64) uint64 { return subtract(at, then) }

func (h Health) switchPercent(at uint64) (uint8, bool) {
	percent, found := uint8(0), false
	add := func(value *uint8, reported uint64) {
		if value != nil && since(at, reported) <= RemainingFreshSeconds && (!found || *value < percent) {
			percent, found = *value, true
		}
	}
	add(h.FiveHourPercent, h.FiveHourAt)
	add(h.RemainingPercent, h.CheckedAt)
	return percent, found
}

func (h Health) nearlyExhausted(at uint64) bool {
	percent, ok := h.switchPercent(at)
	return h.State == HealthOK && ok && percent <= FiveHourSwitchPercent
}

// selectable means no cooldown and no exhausted window that has not reset.
func (h Health) selectable(at uint64) bool {
	usable := h.State == HealthOK || h.CooldownUntil <= at
	blocked := h.ResetAt > at && h.ResetAt <= addSaturated(at, MaxResetSeconds)
	return usable && !blocked
}

func (h Health) validate() error {
	if since(h.CooldownUntil, h.CheckedAt) > QuotaCooldownSeconds {
		return invalidRequest("account cooldown is too long")
	}
	if d := h.Detail; d != nil && (len(*d) > MaxDetailChars || strings.ContainsAny(*d, "\r\n")) {
		return invalidRequest("account detail is invalid")
	}
	return nil
}

// Account is one stored credential of a provider.
type Account struct {
	ID         string     `json:"id"`
	Label      *string    `json:"label"`
	Credential Credential `json:"credential"`
	Health     Health     `json:"health" wire:"default"`
	// LastUsedAt is zero when unknown.
	LastUsedAt uint64 `json:"last_used_at" wire:"default"`
}

// AccountInfo is display metadata. It never has a secret.
type AccountInfo struct {
	ID               string               `json:"id"`
	Label            *string              `json:"label"`
	Selected         bool                 `json:"selected"`
	State            HealthState          `json:"state"`
	RemainingPercent *uint8               `json:"remaining_percent"`
	CooldownUntil    uint64               `json:"cooldown_until"`
	LastUsedAt       uint64               `json:"last_used_at"`
	Kind             protocol.AccountKind `json:"kind"`
	ExpiresAt        *uint64              `json:"expires_at,omitzero"`
}

// Info returns the display metadata.
func (a Account) Info(selected bool) AccountInfo {
	info := AccountInfo{ID: a.ID, Label: a.Label, Selected: selected, State: a.Health.State,
		RemainingPercent: a.Health.RemainingPercent, CooldownUntil: a.Health.CooldownUntil,
		LastUsedAt: a.LastUsedAt, Kind: protocol.AccountAPIKey}
	if email, ok := a.Credential.Email(); info.Label == nil && ok {
		info.Label = &email
	}
	if oauth := a.Credential.OAuth; oauth != nil {
		expires := oauth.ExpiresAt
		info.Kind, info.ExpiresAt = protocol.AccountOAuth, &expires
	}
	return info
}

// ResolveKey selects the first key that is set: explicit, environment, stored.
func ResolveKey(explicit, environment, stored *string) (Secret, error) {
	for _, key := range []*string{explicit, environment, stored} {
		if key == nil {
			continue
		}
		if *key == "" || strings.TrimSpace(*key) != *key || strings.ContainsAny(*key, "\r\n") {
			return Secret{}, invalidRequest("API key is empty or contains invalid whitespace")
		}
		return NewSecret(*key), nil
	}
	return Secret{}, invalidRequest(NoAPIKey)
}

type storeData struct {
	Version  uint32               `json:"version"`
	Accounts map[string][]Account `json:"accounts" wire:"default"`
	Selected map[string]string    `json:"selected" wire:"default"`
	// Order is the provider priority order by account id.
	Order map[string][]string `json:"order" wire:"default"`
}

func emptyStore() storeData {
	return storeData{StoreVersion, map[string][]Account{}, map[string]string{}, map[string][]string{}}
}

// ordered returns the accounts in priority order. Ids that the order does not
// name keep their insertion position after the ranked ids.
func (s storeData) ordered(provider string) []Account {
	accounts := slices.Clone(s.Accounts[provider])
	order := s.Order[provider]
	if len(order) == 0 {
		return accounts
	}
	out := []Account{}
	has := func(id string) func(Account) bool { return func(a Account) bool { return a.ID == id } }
	for _, id := range order {
		if i := slices.IndexFunc(accounts, has(id)); i >= 0 && !slices.ContainsFunc(out, has(id)) {
			out = append(out, accounts[i])
		}
	}
	for _, account := range accounts {
		if !slices.ContainsFunc(out, has(account.ID)) {
			out = append(out, account)
		}
	}
	return out
}

func (s storeData) active(provider string, at uint64) (Account, bool) {
	accounts := s.ordered(provider)
	selected := s.Selected[provider]
	current := slices.IndexFunc(accounts, func(a Account) bool { return a.ID == selected && a.Health.selectable(at) })
	if current < 0 {
		current = slices.IndexFunc(accounts, func(a Account) bool { return a.Health.selectable(at) })
	}
	if current < 0 {
		return Account{}, false
	}
	// A nearly exhausted account yields to a sibling that is unknown or has
	// more quota. The stored selection does not change.
	if accounts[current].Health.nearlyExhausted(at) {
		best, bestPercent := -1, uint8(0)
		for i, a := range accounts {
			if i == current || !a.Health.selectable(at) || a.Health.nearlyExhausted(at) {
				continue
			}
			if percent, _ := a.Health.switchPercent(at); best < 0 || percent >= bestPercent {
				best, bestPercent = i, percent
			}
		}
		if best >= 0 {
			current = best
		}
	}
	return accounts[current], true
}

// CredentialStore is the credential file. Every operation locks it.
type CredentialStore struct {
	Path string
	// Legacy is a read-only source that applies while Path does not exist.
	Legacy string
}

func (c CredentialStore) lock() (*os.File, error) {
	if c.Path == "" {
		return nil, invalidRequest("credential path needs a parent")
	}
	if err := os.MkdirAll(filepath.Dir(c.Path), 0o700); err != nil {
		return nil, &Error{Kind: IO, Err: err}
	}
	name := strings.TrimSuffix(c.Path, filepath.Ext(c.Path)) + ".lock"
	file, err := os.OpenFile(name, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, &Error{Kind: IO, Err: err}
	}
	for attempt := 0; ; attempt++ {
		err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		switch {
		case err == nil:
			return file, nil
		case !errors.Is(err, syscall.EWOULDBLOCK):
			return nil, &Error{Kind: IO, Err: errors.Join(err, file.Close())}
		case attempt >= 49:
			if closeErr := file.Close(); closeErr != nil {
				return nil, errors.Join(ErrStoreBusy, &Error{Kind: IO, Err: closeErr})
			}
			return nil, ErrStoreBusy
		}
		time.Sleep(time.Millisecond)
	}
}

func readStore(path string) (storeData, bool, error) {
	var none storeData
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if errors.Is(err, fs.ErrNotExist) {
		return none, false, nil
	}
	if err != nil {
		return none, false, &Error{Kind: IO, Err: err}
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return none, false, &Error{Kind: IO, Err: err}
	}
	if info.Mode().Perm()&0o077 != 0 {
		return none, false, invalidRequest("credential file must be owner-only")
	}
	data, err := io.ReadAll(io.LimitReader(file, maxStoreBytes+1))
	if err != nil {
		return none, false, &Error{Kind: IO, Err: err}
	}
	if len(data) > maxStoreBytes {
		return none, false, invalidRequest("credential store is too large")
	}
	v, err := parseValue(data)
	if err != nil {
		return none, false, invalidRequest("credential store is invalid JSON; contents were not logged")
	}
	schema := invalidRequest("credential store has an invalid schema")
	if !v.has("version") {
		store, err := migrate(data)
		if err != nil {
			return none, false, schema
		}
		return store, true, nil
	}
	store := emptyStore()
	if protocol.Decode(data, &store) != nil {
		return none, false, schema
	}
	if store.Version != StoreVersion {
		return none, false, invalidRequest("credential store version is not supported")
	}
	return store, true, nil
}

func stableID(text string) string {
	sum := sha256.Sum256([]byte(text))
	return fmt.Sprintf("account-%016x", binary.BigEndian.Uint64(sum[:8]))
}

// migrate reads the provider-keyed map of older releases.
func migrate(data []byte) (storeData, error) {
	var legacy map[string]jsontext.Value
	if err := json.Unmarshal(data, &legacy); err != nil {
		return storeData{}, err
	}
	store := emptyStore()
	for provider, raw := range legacy {
		var credential Credential
		if err := json.Unmarshal(raw, &credential); err != nil {
			return storeData{}, err
		}
		store.Accounts[provider] = []Account{{ID: stableID("legacy:" + provider), Credential: credential}}
	}
	return store, nil
}

// write replaces the file atomically with owner-only permissions.
func (c CredentialStore) write(store storeData) error {
	data, err := json.Marshal(store, json.Deterministic(true))
	if err != nil {
		return invalidRequest("credential serialization failed")
	}
	directory := filepath.Dir(c.Path)
	err = func() (err error) {
		temporary, err := os.CreateTemp(directory, ".credentials-*")
		if err != nil {
			return err
		}
		defer func() {
			if removeErr := os.Remove(temporary.Name()); removeErr != nil && !errors.Is(removeErr, fs.ErrNotExist) {
				err = errors.Join(err, removeErr)
			}
		}()
		defer func() {
			if closeErr := temporary.Close(); closeErr != nil {
				err = errors.Join(err, closeErr)
			}
		}()
		if err := temporary.Chmod(0o600); err != nil {
			return err
		}
		if _, err := temporary.Write(data); err != nil {
			return err
		}
		if err := temporary.Sync(); err != nil {
			return err
		}
		if err := os.Rename(temporary.Name(), c.Path); err != nil {
			return err
		}
		parent, err := os.Open(directory)
		if err != nil {
			return err
		}
		defer func() {
			if closeErr := parent.Close(); closeErr != nil {
				err = errors.Join(err, closeErr)
			}
		}()
		return parent.Sync()
	}()
	if err != nil {
		return &Error{Kind: IO, Err: err}
	}
	return nil
}

func (c CredentialStore) readLocked() (*os.File, storeData, error) {
	lock, err := c.lock()
	if err != nil {
		return nil, storeData{}, err
	}
	store, found, err := readStore(c.Path)
	// Migrate the legacy file once, under the lock. The source stays.
	if err == nil && !found && c.Legacy != "" {
		if store, found, err = readStore(c.Legacy); err == nil && found {
			err = c.write(store)
		}
	}
	if err != nil {
		cleanup.Close(lock)
		return nil, storeData{}, err
	}
	if !found {
		store = emptyStore()
	}
	return lock, store, nil
}

// Snapshot is one consistent read of the store.
type Snapshot struct{ store storeData }

// Snapshot reads the store once.
func (c CredentialStore) Snapshot() (Snapshot, error) {
	lock, store, err := c.readLocked()
	if err != nil {
		return Snapshot{emptyStore()}, err
	}
	cleanup.Close(lock)
	return Snapshot{store}, nil
}

// Accounts returns the accounts of a provider in priority order.
func (s Snapshot) Accounts(provider string) []Account { return s.store.ordered(provider) }

// SelectedID returns the selected account id, or "".
func (s Snapshot) SelectedID(provider string) string { return s.store.Selected[provider] }

// Active is the selected account, else the first usable one.
func (s Snapshot) Active(provider string, at uint64) (Account, bool) {
	return s.store.active(provider, at)
}

// Infos returns the display metadata of a provider.
func (s Snapshot) Infos(provider string) []AccountInfo {
	out := []AccountInfo{}
	for _, account := range s.store.ordered(provider) {
		out = append(out, account.Info(account.ID == s.store.Selected[provider]))
	}
	return out
}

// AllInfos returns the display metadata of every provider.
func (s Snapshot) AllInfos() map[string][]AccountInfo {
	out := map[string][]AccountInfo{}
	for provider := range maps.Keys(s.store.Accounts) {
		out[provider] = s.Infos(provider)
	}
	return out
}

// NextUsable is the next usable account after the given one, at most one cycle.
func (s Snapshot) NextUsable(provider, after string, at uint64) (Account, bool) {
	accounts := s.store.ordered(provider)
	start := slices.IndexFunc(accounts, func(a Account) bool { return a.ID == after }) + 1
	for i := range accounts {
		a := accounts[(start+i)%len(accounts)]
		if a.ID != after && a.Health.selectable(at) {
			return a, true
		}
	}
	return Account{}, false
}

// HasQuota reports whether a request can start. An empty pool is the decision of
// the caller, which can hold an environment key.
func (s Snapshot) HasQuota(provider string, at uint64) bool {
	accounts := s.store.Accounts[provider]
	return len(accounts) == 0 || slices.ContainsFunc(accounts, func(a Account) bool { return a.Health.selectable(at) })
}

// Get is the selected or first credential. Health does not hide it.
func (s Snapshot) Get(provider string) (Credential, bool) {
	accounts := s.store.Accounts[provider]
	if len(accounts) == 0 {
		return Credential{}, false
	}
	i := slices.IndexFunc(accounts, func(a Account) bool { return a.ID == s.store.Selected[provider] })
	return accounts[max(i, 0)].Credential, true
}

func (c CredentialStore) update(change func(*storeData) error) error {
	lock, store, err := c.readLocked()
	if err != nil {
		return err
	}
	defer cleanup.Close(lock)
	if err := change(&store); err != nil {
		return err
	}
	return c.write(store)
}

var errNoAccount = invalidRequest("account does not exist")

func (s *storeData) account(provider, id string) *Account {
	accounts := s.Accounts[provider]
	if i := slices.IndexFunc(accounts, func(a Account) bool { return a.ID == id }); i >= 0 {
		return &accounts[i]
	}
	return nil
}

// change edits one account. A missing account is an error only when required.
func (c CredentialStore) change(provider, id string, required bool, edit func(*Account)) error {
	return c.update(func(s *storeData) error {
		if a := s.account(provider, id); a != nil {
			edit(a)
		} else if required {
			return errNoAccount
		}
		return nil
	})
}

// MoveAccount moves an account up (-1) or down (1). A move clears the single
// selection. It returns false at the end of the list.
func (c CredentialStore) MoveAccount(provider, id string, delta int) (bool, error) {
	if delta != -1 && delta != 1 {
		return false, invalidRequest("account move is -1 or 1")
	}
	moved := false
	err := c.update(func(s *storeData) error {
		var order []string
		for _, a := range s.ordered(provider) {
			order = append(order, a.ID)
		}
		index := slices.Index(order, id)
		if index < 0 {
			return errNoAccount
		}
		target := index + delta
		if target < 0 || target >= len(order) {
			return nil
		}
		order[index], order[target] = order[target], order[index]
		s.Order[provider], moved = order, true
		delete(s.Selected, provider)
		return nil
	})
	return moved, err
}

func (s *storeData) add(provider string, credential Credential, label *string) (Account, error) {
	accounts := s.Accounts[provider]
	if len(accounts) >= MaxAccounts {
		return Account{}, invalidRequest("account pool has reached its limit")
	}
	var random [8]byte
	id := ""
	for id == "" || s.account(provider, id) != nil {
		rand.Read(random[:])
		id = fmt.Sprintf("account-%016x", binary.BigEndian.Uint64(random[:]))
	}
	account := Account{ID: id, Label: label, Credential: credential}
	s.Accounts[provider] = append(accounts, account)
	return account, nil
}

// AddAccount appends an account.
func (c CredentialStore) AddAccount(provider string, credential Credential, label *string) (Account, error) {
	if err := validLabel(label); err != nil {
		return Account{}, err
	}
	var account Account
	err := c.update(func(s *storeData) (err error) {
		account, err = s.add(provider, credential, label)
		return err
	})
	return account, err
}

// UpsertAccount adds an account or replaces the same identity.
func (c CredentialStore) UpsertAccount(provider string, credential Credential) (Account, error) {
	identity := credential.Identity()
	var account Account
	err := c.update(func(s *storeData) (err error) {
		accounts := s.Accounts[provider]
		i := slices.IndexFunc(accounts, func(a Account) bool { return a.Credential.Identity() == identity })
		if i >= 0 {
			accounts[i].Credential, accounts[i].Health = credential, Health{}
			account = accounts[i]
			return nil
		}
		account, err = s.add(provider, credential, nil)
		return err
	})
	return account, err
}

// Touch records the use of an account, at most once per minute.
func (c CredentialStore) Touch(provider, id string, at uint64) error {
	snapshot, err := c.Snapshot()
	if err != nil {
		return err
	}
	if a := snapshot.store.account(provider, id); a != nil && since(at, a.LastUsedAt) < LastUsedGranularity {
		return nil
	}
	return c.change(provider, id, false, func(a *Account) { a.LastUsedAt = at })
}

// LabelIfEmpty sets a label only when the account has none.
func (c CredentialStore) LabelIfEmpty(provider, id, label string) error {
	if err := validLabel(&label); err != nil {
		return err
	}
	return c.change(provider, id, false, func(a *Account) {
		if a.Label == nil {
			a.Label = &label
		}
	})
}

// RemoveAccount removes one account and reports whether it existed.
func (c CredentialStore) RemoveAccount(provider, id string) (bool, error) {
	removed := false
	err := c.update(func(s *storeData) error {
		if s.account(provider, id) == nil {
			return nil
		}
		removed = true
		s.Accounts[provider] = slices.DeleteFunc(s.Accounts[provider], func(a Account) bool { return a.ID == id })
		if s.Selected[provider] == id {
			delete(s.Selected, provider)
		}
		if order, ok := s.Order[provider]; ok {
			s.Order[provider] = slices.DeleteFunc(order, func(other string) bool { return other == id })
		}
		return nil
	})
	return removed, err
}

// Select stores the selected account. An empty id clears it.
func (c CredentialStore) Select(provider, id string) error {
	return c.update(func(s *storeData) error {
		if id == "" {
			delete(s.Selected, provider)
		} else if s.account(provider, id) == nil {
			return errNoAccount
		} else {
			s.Selected[provider] = id
		}
		return nil
	})
}

// RecordRemaining records reported quota. Zero blocks the account until resetAt
// or until a fresh report shows recovery.
func (c CredentialStore) RecordRemaining(provider, id string, percent uint8, resetAt, at uint64) error {
	return c.change(provider, id, false, func(a *Account) {
		h := &a.Health
		if h.State == HealthError {
			return
		}
		// A positive report replaces an earlier empty window. A rejection
		// cooldown without an empty window stays.
		if percent > 0 && h.State == HealthQuota && h.RemainingPercent != nil && *h.RemainingPercent == 0 {
			h.State = HealthOK
		}
		bounded := min(percent, 100)
		h.RemainingPercent, h.ResetAt = &bounded, 0
		if resetAt > at && resetAt <= addSaturated(at, MaxResetSeconds) {
			h.ResetAt = resetAt
		}
		if h.State != HealthOK {
			return
		}
		h.CheckedAt, h.CooldownUntil, h.Detail = at, 0, nil
		if percent == 0 {
			detail := "quota exhausted"
			h.State, h.CooldownUntil, h.Detail = HealthQuota, addSaturated(at, QuotaCooldownSeconds), &detail
		}
	})
}

// MarkQuota records a quota rejection. The reported windows stay.
func (c CredentialStore) MarkQuota(provider, id string, at uint64) error {
	return c.change(provider, id, true, func(a *Account) {
		detail := "quota exhausted"
		h := &a.Health
		h.State, h.CheckedAt, h.CooldownUntil, h.Detail = HealthQuota, at, addSaturated(at, QuotaCooldownSeconds), &detail
	})
}

// RecordFiveHour records the remaining percent of the 5h window.
func (c CredentialStore) RecordFiveHour(provider, id string, percent uint8, at uint64) error {
	return c.change(provider, id, false, func(a *Account) {
		bounded := min(percent, 100)
		a.Health.FiveHourPercent, a.Health.FiveHourAt = &bounded, at
	})
}

// SetHealth replaces the health of an account.
func (c CredentialStore) SetHealth(provider, id string, health Health) error {
	if err := health.validate(); err != nil {
		return err
	}
	return c.change(provider, id, true, func(a *Account) { a.Health = health })
}

// ReplaceRefreshed stores a refreshed credential only while the identity still
// matches. It returns the stored credential, which wins a refresh race.
func (c CredentialStore) ReplaceRefreshed(provider, id, identity string, updated Credential) (Credential, error) {
	out := updated
	err := c.change(provider, id, true, func(a *Account) {
		if a.Credential.Identity() != identity {
			out = a.Credential
		} else {
			a.Credential = updated
		}
	})
	return out, err
}

// Put replaces the selected or first account. It never adds a second slot.
func (c CredentialStore) Put(provider string, credential Credential) error {
	return c.update(func(s *storeData) error {
		accounts := s.Accounts[provider]
		if len(accounts) == 0 {
			_, err := s.add(provider, credential, nil)
			return err
		}
		i := max(slices.IndexFunc(accounts, func(a Account) bool { return a.ID == s.Selected[provider] }), 0)
		accounts[i].Credential, accounts[i].Health = credential, Health{}
		return nil
	})
}

// Remove removes every account of a provider.
func (c CredentialStore) Remove(provider string) error {
	return c.update(func(s *storeData) error {
		delete(s.Accounts, provider)
		delete(s.Selected, provider)
		return nil
	})
}

// ValidEmail reports a bounded single-line address with one @.
func ValidEmail(email string) bool {
	return email != "" && len(email) <= MaxDetailChars && strings.Count(email, "@") == 1 &&
		!strings.ContainsFunc(email, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) })
}

func validLabel(label *string) error {
	if label != nil && (*label == "" || len(*label) > MaxDetailChars || strings.ContainsAny(*label, "\r\n") ||
		strings.TrimSpace(*label) != *label) {
		return invalidRequest("account label is invalid")
	}
	return nil
}
