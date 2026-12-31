package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"maps"
	"slices"
)

func enumText[T ~uint8](names []string, value T) ([]byte, error) {
	if int(value) >= len(names) {
		return nil, fmt.Errorf("unknown variant %d", value)
	}
	return []byte(names[value]), nil
}

func parseEnum[T ~uint8](names []string, text []byte, value *T) error {
	index := slices.Index(names, string(text))
	if index < 0 {
		return fmt.Errorf("unknown variant %q", text)
	}
	*value = T(index)
	return nil
}

// AccountKind is the authentication method behind an account.
type AccountKind uint8

// Account kinds.
const (
	AccountOAuth AccountKind = iota
	AccountAPIKey
)

var accountKinds = []string{"oauth", "api_key"}

// MarshalText writes the wire name.
func (v AccountKind) MarshalText() ([]byte, error) { return enumText(accountKinds, v) }

// UnmarshalText reads the wire name.
func (v *AccountKind) UnmarshalText(b []byte) error { return parseEnum(accountKinds, b, v) }

// AccountStatus is the health of an account.
type AccountStatus uint8

// Account states.
const (
	AccountOK AccountStatus = iota
	AccountQuotaExhausted
	AccountError
)

var accountStatuses = []string{"ok", "quota", "error"}

// MarshalText writes the wire name.
func (v AccountStatus) MarshalText() ([]byte, error) { return enumText(accountStatuses, v) }

// UnmarshalText reads the wire name.
func (v *AccountStatus) UnmarshalText(b []byte) error { return parseEnum(accountStatuses, b, v) }

// AccountSummary is a sanitized account identity. It never holds credentials.
type AccountSummary struct {
	Provider         string        `json:"provider"`
	AccountID        string        `json:"account_id"`
	Label            *string       `json:"label"`
	Kind             AccountKind   `json:"kind"`
	Active           bool          `json:"active"`
	Status           AccountStatus `json:"status"`
	RemainingPercent *uint8        `json:"remaining_percent"`
	CooldownUntil    uint64        `json:"cooldown_until"`
	ExpiresAt        *uint64       `json:"expires_at,omitzero"`
	LastUsedAt       *uint64       `json:"last_used_at,omitzero"`
}

func (AccountSummary) closed() {}

// QuotaWindow is one provider quota window.
type QuotaWindow struct {
	RemainingPercent uint8 `json:"remaining_percent"`
	// ResetsAt is in Unix seconds. Zero means unknown.
	ResetsAt uint64 `json:"resets_at"`
}

// AccountQuota holds the quota windows of one provider.
type AccountQuota struct {
	FiveHour *QuotaWindow `json:"five_hour,omitzero"`
	Weekly   *QuotaWindow `json:"weekly,omitzero"`
	Monthly  *QuotaWindow `json:"monthly,omitzero"`
}

// UsageStats is local usage in one period.
type UsageStats struct {
	Interactions uint64 `json:"interactions" wire:"default"`
	InputTokens  uint64 `json:"input_tokens" wire:"default"`
	OutputTokens uint64 `json:"output_tokens" wire:"default"`
}

// LocalUsage is the history that this client recorded.
type LocalUsage struct {
	SevenDays  UsageStats `json:"seven_days" wire:"default"`
	ThirtyDays UsageStats `json:"thirty_days" wire:"default"`
}

// UsageAccount is one dashboard row.
type UsageAccount struct {
	Provider      string        `json:"provider"`
	AccountID     string        `json:"account_id"`
	Label         *string       `json:"label"`
	Kind          AccountKind   `json:"kind"`
	Active        bool          `json:"active"`
	Status        AccountStatus `json:"status"`
	CooldownUntil uint64        `json:"cooldown_until"`
	ExpiresAt     *uint64       `json:"expires_at,omitzero"`
	LastUsedAt    *uint64       `json:"last_used_at,omitzero"`
	Quota         AccountQuota  `json:"quota"`
	QuotaError    *string       `json:"quota_error,omitzero"`
	Local         LocalUsage    `json:"local"`
}

// FavoriteUpdate marks or unmarks one prompt.
type FavoriteUpdate struct {
	Session  string `json:"session"`
	PromptID uint64 `json:"prompt_id"`
	Favorite bool   `json:"favorite"`
}

func (FavoriteUpdate) closed() {}

// Page is a display page identity. A nil Archived means an unknown state.
type Page struct {
	PromptID uint64 `json:"prompt_id"`
	Index    uint   `json:"index"`
	Archived *bool  `json:"archived"`
	Favorite bool   `json:"favorite" wire:"default"`
	Detached bool   `json:"detached" wire:"default"`
}

// Limits of running work in one session.
const (
	MaxRunningJobs     = 10
	MaxRunningServices = 5
)

// JobKind separates awaited jobs from services.
type JobKind uint8

// Job kinds.
const (
	KindJob JobKind = iota
	KindService
)

var jobKinds = []string{"job", "service"}

// MarshalText writes the wire name.
func (v JobKind) MarshalText() ([]byte, error) { return enumText(jobKinds, v) }

// UnmarshalText reads the wire name.
func (v *JobKind) UnmarshalText(b []byte) error { return parseEnum(jobKinds, b, v) }

// JobStatus is the state of a job.
type JobStatus uint8

// Job states.
const (
	JobRunning JobStatus = iota
	JobSucceeded
	JobFailed
	JobTimedOut
	JobStalled
	JobBlocked
	JobCancelled
	JobInterrupted
)

var jobStatuses = []string{"running", "succeeded", "failed", "timed_out", "stalled", "blocked", "cancelled", "interrupted"}

// MarshalText writes the wire name.
func (v JobStatus) MarshalText() ([]byte, error) { return enumText(jobStatuses, v) }

// UnmarshalText reads the wire name.
func (v *JobStatus) UnmarshalText(b []byte) error { return parseEnum(jobStatuses, b, v) }

// JobSummary is the state of one job.
type JobSummary struct {
	SessionID           string    `json:"session_id"`
	ID                  string    `json:"id"`
	OwnerTurn           string    `json:"owner_turn" wire:"default"`
	Kind                JobKind   `json:"kind" wire:"default"`
	Status              JobStatus `json:"status"`
	Sequence            uint64    `json:"sequence"`
	ExitCode            *int32    `json:"exit_code"`
	Truncated           bool      `json:"truncated"`
	CancellationPending bool      `json:"cancellation_pending"`
}

func (JobSummary) closed() {}

// JobEntry is a job row for menu listings. Times are Unix seconds.
type JobEntry struct {
	SessionID  string    `json:"session_id"`
	ID         string    `json:"id"`
	Kind       JobKind   `json:"kind" wire:"default"`
	Status     JobStatus `json:"status"`
	ExitCode   *int32    `json:"exit_code"`
	Command    string    `json:"command"`
	StartedAt  uint64    `json:"started_at"`
	FinishedAt uint64    `json:"finished_at"`
}

func (JobEntry) closed() {}

// AgentSummary is a delegated agent row for menu listings.
type AgentSummary struct {
	SessionID       string  `json:"session_id"`
	ID              string  `json:"id"`
	Task            string  `json:"task"`
	Status          string  `json:"status"`
	StartedAt       uint64  `json:"started_at"`
	FinishedAt      uint64  `json:"finished_at"`
	Output          string  `json:"output"`
	OutputTruncated bool    `json:"output_truncated"`
	Error           *string `json:"error"`
}

func (AgentSummary) closed() {}

// AgentMessage is one observable agent activity entry.
type AgentMessage struct {
	Role    string  `json:"role"`
	Text    string  `json:"text"`
	Tool    *string `json:"tool"`
	IsError bool    `json:"is_error"`
}

func (AgentMessage) closed() {}

// RequestActivity is the observable state of a model request.
type RequestActivity uint8

// Request activities.
const (
	WaitingForModel RequestActivity = iota
	Thinking
	Retrying
	SwitchingAccount
	SwitchingModel
)

var activities = []string{"waiting_for_model", "thinking", "retrying", "switching_account", "switching_model"}

// MarshalText writes the wire name.
func (v RequestActivity) MarshalText() ([]byte, error) { return enumText(activities, v) }

// UnmarshalText reads the wire name.
func (v *RequestActivity) UnmarshalText(b []byte) error { return parseEnum(activities, b, v) }

// ApprovalRequest is an approval payload. Extra keeps unknown fields.
type ApprovalRequest struct {
	Session    string                    `json:"session" wire:"default"`
	ID         string                    `json:"id" wire:"default"`
	Digest     string                    `json:"digest" wire:"default"`
	ToolID     *string                   `json:"tool_id"`
	Name       string                    `json:"name" wire:"default"`
	Arguments  jsontext.Value            `json:"arguments" wire:"default"`
	Risk       *string                   `json:"risk"`
	Reasons    []string                  `json:"reasons" wire:"default"`
	Operations []string                  `json:"operations" wire:"default"`
	Extra      map[string]jsontext.Value `json:",embed"`
}

// UsageTotals holds the token totals of one session.
type UsageTotals struct {
	InputTokens      uint64 `json:"input_tokens" wire:"default"`
	OutputTokens     uint64 `json:"output_tokens" wire:"default"`
	CacheReadTokens  uint64 `json:"cache_read_tokens" wire:"default"`
	CacheWriteTokens uint64 `json:"cache_write_tokens" wire:"default"`
	PromptTokens     uint64 `json:"prompt_tokens" wire:"default"`
}

type snapshotFields struct {
	Session          string      `json:"session" wire:"default"`
	StateDir         string      `json:"state_dir" wire:"default"`
	Workspace        string      `json:"workspace" wire:"default"`
	Mode             string      `json:"mode" wire:"default"`
	ApprovalPolicy   string      `json:"approval_policy" wire:"default"`
	RouteRole        string      `json:"route_role" wire:"default"`
	PageCount        uint64      `json:"page_count" wire:"default"`
	Usage            UsageTotals `json:"usage" wire:"default"`
	RawHistoryBytes  uint64      `json:"raw_history_bytes" wire:"default"`
	HistoryEntries   uint64      `json:"history_entries" wire:"default"`
	SnapshotTruncate bool        `json:"snapshot_truncated" wire:"default"`
	ReadOnlyHost     bool        `json:"read_only_host" wire:"default"`
	ModeLocked       bool        `json:"mode_locked" wire:"default"`
	AutoResumed      bool        `json:"auto_resumed" wire:"default"`
	ADHD             bool        `json:"adhd" wire:"default"`
}

// StateSnapshot is the payload of a state event. Extra holds every other field.
type StateSnapshot struct {
	snapshotFields
	Extra map[string]jsontext.Value
}

// MarshalJSON writes the typed fields and then Extra, which wins.
func (s StateSnapshot) MarshalJSON() ([]byte, error) {
	data, err := json.Marshal(s.snapshotFields)
	if err != nil {
		return nil, err
	}
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(data, &fields); err != nil {
		return nil, err
	}
	maps.Copy(fields, s.Extra)
	return json.Marshal(fields)
}

// UnmarshalJSON requires the typed fields to have their types.
func (s *StateSnapshot) UnmarshalJSON(data []byte) error {
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(data, &fields); err != nil {
		return err
	}
	var typed snapshotFields
	if err := Decode(data, &typed); err != nil {
		return err
	}
	known, err := json.Marshal(typed)
	if err != nil {
		return err
	}
	var names map[string]jsontext.Value
	if err := json.Unmarshal(known, &names); err != nil {
		return err
	}
	for name := range names {
		delete(fields, name)
	}
	*s = StateSnapshot{typed, fields}
	return nil
}

// SnapshotFromJSON converts a snapshot object. A typed field of an unexpected
// shape keeps the whole object in Extra, so an event does not fail.
func SnapshotFromJSON(data []byte) StateSnapshot {
	var snapshot StateSnapshot
	if snapshot.UnmarshalJSON(data) == nil {
		return snapshot
	}
	var fields map[string]jsontext.Value
	if json.Unmarshal(data, &fields) != nil {
		return StateSnapshot{}
	}
	return StateSnapshot{Extra: fields}
}
