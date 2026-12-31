package protocol

import "encoding/json/jsontext"

// EventKind is the name and data of one event.
type EventKind interface{ EventName() string }

// ToolApprovalRequestedEvent is the "tool_approval_requested" event.
type ToolApprovalRequestedEvent struct {
	Request ApprovalRequest `json:"request"`
}

// EventName returns "tool_approval_requested".
func (ToolApprovalRequestedEvent) EventName() string { return "tool_approval_requested" }

// SteeringAppliedEvent is the "steering_applied" event.
type SteeringAppliedEvent struct {
	ID       string `json:"id"`
	Text     string `json:"text"`
	PromptID uint64 `json:"prompt_id"`
}

// EventName returns "steering_applied".
func (SteeringAppliedEvent) EventName() string { return "steering_applied" }

// SteeringRejectedEvent is the "steering_rejected" event.
type SteeringRejectedEvent struct {
	ID string `json:"id"`
}

// EventName returns "steering_rejected".
func (SteeringRejectedEvent) EventName() string { return "steering_rejected" }

// TasksStateEvent is the "tasks_state" event.
type TasksStateEvent struct {
	Board TaskBoard `json:"board"`
}

// EventName returns "tasks_state".
func (TasksStateEvent) EventName() string { return "tasks_state" }

// QuestionStateEvent is the "question_state" event.
type QuestionStateEvent struct {
	SessionID string    `json:"session_id"`
	Question  *Question `json:"question"`
}

// EventName returns "question_state".
func (QuestionStateEvent) EventName() string { return "question_state" }

// JobsStateEvent is the "jobs_state" event.
type JobsStateEvent struct {
	SessionID string       `json:"session_id"`
	Jobs      []JobSummary `json:"jobs"`
}

// EventName returns "jobs_state".
func (JobsStateEvent) EventName() string { return "jobs_state" }

// AccountsStateEvent is the "accounts_state" event.
type AccountsStateEvent struct {
	Accounts []AccountSummary `json:"accounts"`
}

// EventName returns "accounts_state".
func (AccountsStateEvent) EventName() string { return "accounts_state" }

// JobCompletedEvent is the "job_completed" event.
type JobCompletedEvent struct {
	Job JobSummary `json:"job"`
}

// EventName returns "job_completed".
func (JobCompletedEvent) EventName() string { return "job_completed" }

// JobStorageErrorEvent is the "job_storage_error" event.
type JobStorageErrorEvent struct {
	SessionID string `json:"session_id"`
	Message   string `json:"message"`
}

// EventName returns "job_storage_error".
func (JobStorageErrorEvent) EventName() string { return "job_storage_error" }

// NoticeEvent is the "notice" event.
type NoticeEvent struct {
	Message string `json:"message"`
}

// EventName returns "notice".
func (NoticeEvent) EventName() string { return "notice" }

// LocalBlockEvent is the "local_block" event.
type LocalBlockEvent struct {
	Kind string `json:"kind"`
	Text string `json:"text"`
}

// EventName returns "local_block".
func (LocalBlockEvent) EventName() string { return "local_block" }

// TurnStartedEvent is the "turn_started" event.
type TurnStartedEvent struct{}

// EventName returns "turn_started".
func (TurnStartedEvent) EventName() string { return "turn_started" }

// RouteEvent is the "route" event.
type RouteEvent struct {
	Provider      *string `json:"provider"`
	Model         string  `json:"model"`
	Role          *string `json:"role"`
	Thinking      *string `json:"thinking"`
	ContextTokens *uint64 `json:"context_tokens"`
}

// EventName returns "route".
func (RouteEvent) EventName() string { return "route" }

// RequestActivityEvent is the "request_activity" event.
type RequestActivityEvent struct {
	Activity RequestActivity `json:"activity"`
}

// EventName returns "request_activity".
func (RequestActivityEvent) EventName() string { return "request_activity" }

// ContextCompactionEvent is the "context_compaction" event.
type ContextCompactionEvent struct {
	Active bool    `json:"active"`
	Stage  *string `json:"stage"`
}

// EventName returns "context_compaction".
func (ContextCompactionEvent) EventName() string { return "context_compaction" }

// CompactionReportEvent is the "compaction_report" event.
type CompactionReportEvent struct {
	ElapsedMS       uint64 `json:"elapsed_ms"`
	InputTokens     uint64 `json:"input_tokens"`
	OutputTokens    uint64 `json:"output_tokens"`
	CacheReadTokens uint64 `json:"cache_read_tokens"`
	Reused          bool   `json:"reused"`
	Fallback        bool   `json:"fallback"`
	Discarded       bool   `json:"discarded"`
}

// EventName returns "compaction_report".
func (CompactionReportEvent) EventName() string { return "compaction_report" }

// ContextSizeEvent is the "context_size" event.
type ContextSizeEvent struct {
	Tokens    uint64 `json:"tokens"`
	Estimated bool   `json:"estimated"`
}

// EventName returns "context_size".
func (ContextSizeEvent) EventName() string { return "context_size" }

// TurnElapsedEvent is the "turn_elapsed" event.
type TurnElapsedEvent struct {
	ElapsedMS uint64 `json:"elapsed_ms"`
}

// EventName returns "turn_elapsed".
func (TurnElapsedEvent) EventName() string { return "turn_elapsed" }

// PageStateEvent is the "page_state" event.
type PageStateEvent struct {
	Page  Page `json:"page"`
	Total uint `json:"total"`
}

// EventName returns "page_state".
func (PageStateEvent) EventName() string { return "page_state" }

// ContextArchivedEvent is the "context_archived" event.
type ContextArchivedEvent struct {
	Through uint64 `json:"through"`
}

// EventName returns "context_archived".
func (ContextArchivedEvent) EventName() string { return "context_archived" }

// TextDeltaEvent is the "text_delta" event.
type TextDeltaEvent struct {
	Text string `json:"text"`
}

// EventName returns "text_delta".
func (TextDeltaEvent) EventName() string { return "text_delta" }

// ResponseDiscardedEvent is the "response_discarded" event.
type ResponseDiscardedEvent struct {
	TextBytes      uint `json:"text_bytes"`
	ReasoningBytes uint `json:"reasoning_bytes"`
}

// EventName returns "response_discarded".
func (ResponseDiscardedEvent) EventName() string { return "response_discarded" }

// ReasoningDeltaEvent is the "reasoning_delta" event.
type ReasoningDeltaEvent struct {
	Text string `json:"text"`
}

// EventName returns "reasoning_delta".
func (ReasoningDeltaEvent) EventName() string { return "reasoning_delta" }

// SkillEvent is the "skill" event.
type SkillEvent struct {
	Name    string `json:"name"`
	Content string `json:"content"`
}

// EventName returns "skill".
func (SkillEvent) EventName() string { return "skill" }

// ToolStartedEvent is the "tool_started" event.
type ToolStartedEvent struct {
	ID        string         `json:"id"`
	Name      string         `json:"name"`
	Arguments jsontext.Value `json:"arguments" wire:"default"`
}

// EventName returns "tool_started".
func (ToolStartedEvent) EventName() string { return "tool_started" }

// ToolFinishedEvent is the "tool_finished" event.
type ToolFinishedEvent struct {
	ID      string `json:"id"`
	Output  string `json:"output"`
	IsError bool   `json:"is_error"`
}

// EventName returns "tool_finished".
func (ToolFinishedEvent) EventName() string { return "tool_finished" }

// ExecStartedEvent is the "exec_started" event.
type ExecStartedEvent struct {
	ID      string `json:"id"`
	Command string `json:"command"`
}

// EventName returns "exec_started".
func (ExecStartedEvent) EventName() string { return "exec_started" }

// ExecFinishedEvent is the "exec_finished" event.
type ExecFinishedEvent struct {
	ID      string `json:"id"`
	Output  string `json:"output"`
	IsError bool   `json:"is_error"`
}

// EventName returns "exec_finished".
func (ExecFinishedEvent) EventName() string { return "exec_finished" }

// ToolTimingEvent is the "tool_timing" event.
type ToolTimingEvent struct {
	ID         string `json:"id"`
	Name       string `json:"name"`
	DurationMS uint64 `json:"duration_ms"`
}

// EventName returns "tool_timing".
func (ToolTimingEvent) EventName() string { return "tool_timing" }

// VerificationEvidenceEvent is the "verification_evidence" event.
type VerificationEvidenceEvent struct {
	ID               string   `json:"id"`
	Tool             string   `json:"tool"`
	CommandSHA256    string   `json:"command_sha256" wire:"default"`
	StateSHA256      *string  `json:"state_sha256"`
	Status           string   `json:"status" wire:"default"`
	Coverage         []string `json:"coverage" wire:"default"`
	CoverageComplete bool     `json:"coverage_complete" wire:"default"`
	Applicability    string   `json:"applicability" wire:"default"`
	PriorApplicable  bool     `json:"prior_applicable" wire:"default"`
	PriorStatus      *string  `json:"prior_status"`
	InvalidatedBy    *string  `json:"invalidated_by"`
	Reason           *string  `json:"reason"`
}

// EventName returns "verification_evidence".
func (VerificationEvidenceEvent) EventName() string { return "verification_evidence" }

// RequestStartedEvent is the "request_started" event.
type RequestStartedEvent struct {
	RequestID        uint64  `json:"request_id"`
	Purpose          string  `json:"purpose"`
	PromptSHA256     *string `json:"prompt_sha256,omitzero"`
	ToolSchemaSHA256 *string `json:"tool_schema_sha256,omitzero"`
	Profile          *string `json:"profile,omitzero"`
	AgentBackend     *string `json:"agent_backend,omitzero"`
}

// EventName returns "request_started".
func (RequestStartedEvent) EventName() string { return "request_started" }

// RequestCompositionEvent is the "request_composition" event.
type RequestCompositionEvent struct {
	RequestID   uint64            `json:"request_id"`
	Purpose     string            `json:"purpose"`
	Attempt     uint              `json:"attempt"`
	Sizes       map[string]uint64 `json:"sizes"`
	InputTokens *uint64           `json:"input_tokens"`
}

// EventName returns "request_composition".
func (RequestCompositionEvent) EventName() string { return "request_composition" }

// RequestSentEvent is the "request_sent" event.
type RequestSentEvent struct {
	RequestID uint64 `json:"request_id"`
	ElapsedMS uint64 `json:"elapsed_ms"`
}

// EventName returns "request_sent".
func (RequestSentEvent) EventName() string { return "request_sent" }

// RequestHeadersEvent is the "request_headers" event.
type RequestHeadersEvent struct {
	RequestID uint64            `json:"request_id"`
	Status    uint16            `json:"status"`
	Retries   uint              `json:"retries"`
	Headers   map[string]string `json:"headers"`
}

// EventName returns "request_headers".
func (RequestHeadersEvent) EventName() string { return "request_headers" }

// RequestFirstResponseEvent is the "request_first_response" event.
type RequestFirstResponseEvent struct {
	RequestID uint64 `json:"request_id"`
	ElapsedMS uint64 `json:"elapsed_ms"`
}

// EventName returns "request_first_response".
func (RequestFirstResponseEvent) EventName() string { return "request_first_response" }

// RequestFinishedEvent is the "request_finished" event.
type RequestFinishedEvent struct {
	RequestID       uint64  `json:"request_id"`
	ElapsedMS       uint64  `json:"elapsed_ms"`
	FirstResponseMS *uint64 `json:"first_response_ms"`
	Outcome         string  `json:"outcome"`
}

// EventName returns "request_finished".
func (RequestFinishedEvent) EventName() string { return "request_finished" }

// ApprovalEvent is the "approval" event.
type ApprovalEvent struct {
	ApprovalID string `json:"approval_id"`
	Tool       string `json:"tool"`
}

// EventName returns "approval".
func (ApprovalEvent) EventName() string { return "approval" }

// UsageEvent is the "usage" event.
type UsageEvent struct {
	InputTokens      uint64 `json:"input_tokens"`
	OutputTokens     uint64 `json:"output_tokens"`
	CacheReadTokens  uint64 `json:"cache_read_tokens" wire:"default"`
	CacheWriteTokens uint64 `json:"cache_write_tokens" wire:"default"`
}

// EventName returns "usage".
func (UsageEvent) EventName() string { return "usage" }

// PromptWithdrawnEvent is the "prompt_withdrawn" event.
type PromptWithdrawnEvent struct {
	PromptID uint64 `json:"prompt_id"`
}

// EventName returns "prompt_withdrawn".
func (PromptWithdrawnEvent) EventName() string { return "prompt_withdrawn" }

// TurnFinishedEvent is the "turn_finished" event.
type TurnFinishedEvent struct {
	Text      string  `json:"text"`
	Status    string  `json:"status"`
	PromptID  *uint64 `json:"prompt_id"`
	ElapsedMS *uint64 `json:"elapsed_ms"`
}

// EventName returns "turn_finished".
func (TurnFinishedEvent) EventName() string { return "turn_finished" }

// ErrorEvent is the "error" event.
type ErrorEvent struct {
	Message string `json:"message"`
}

// EventName returns "error".
func (ErrorEvent) EventName() string { return "error" }

// RestartingEvent is the "restarting" event.
type RestartingEvent struct {
	Keys []string `json:"keys" wire:"default"`
}

// EventName returns "restarting".
func (RestartingEvent) EventName() string { return "restarting" }

// RestartedEvent is the "restarted" event.
type RestartedEvent struct{}

// EventName returns "restarted".
func (RestartedEvent) EventName() string { return "restarted" }

// StateEvent is the "state" event.
type StateEvent struct {
	Snapshot StateSnapshot `json:"snapshot"`
}

// EventName returns "state".
func (StateEvent) EventName() string { return "state" }

var events = map[string]func() eventDecoder{
	"tool_approval_requested": newEvent[ToolApprovalRequestedEvent],
	"steering_applied":        newEvent[SteeringAppliedEvent],
	"steering_rejected":       newEvent[SteeringRejectedEvent],
	"tasks_state":             newEvent[TasksStateEvent],
	"question_state":          newEvent[QuestionStateEvent],
	"jobs_state":              newEvent[JobsStateEvent],
	"accounts_state":          newEvent[AccountsStateEvent],
	"job_completed":           newEvent[JobCompletedEvent],
	"job_storage_error":       newEvent[JobStorageErrorEvent],
	"notice":                  newEvent[NoticeEvent],
	"local_block":             newEvent[LocalBlockEvent],
	"turn_started":            newUnitEvent[TurnStartedEvent],
	"route":                   newEvent[RouteEvent],
	"request_activity":        newEvent[RequestActivityEvent],
	"context_compaction":      newEvent[ContextCompactionEvent],
	"compaction_report":       newEvent[CompactionReportEvent],
	"context_size":            newEvent[ContextSizeEvent],
	"turn_elapsed":            newEvent[TurnElapsedEvent],
	"page_state":              newEvent[PageStateEvent],
	"context_archived":        newEvent[ContextArchivedEvent],
	"text_delta":              newEvent[TextDeltaEvent],
	"response_discarded":      newEvent[ResponseDiscardedEvent],
	"reasoning_delta":         newEvent[ReasoningDeltaEvent],
	"skill":                   newEvent[SkillEvent],
	"tool_started":            newEvent[ToolStartedEvent],
	"tool_finished":           newEvent[ToolFinishedEvent],
	"exec_started":            newEvent[ExecStartedEvent],
	"exec_finished":           newEvent[ExecFinishedEvent],
	"tool_timing":             newEvent[ToolTimingEvent],
	"verification_evidence":   newEvent[VerificationEvidenceEvent],
	"request_started":         newEvent[RequestStartedEvent],
	"request_composition":     newEvent[RequestCompositionEvent],
	"request_sent":            newEvent[RequestSentEvent],
	"request_headers":         newEvent[RequestHeadersEvent],
	"request_first_response":  newEvent[RequestFirstResponseEvent],
	"request_finished":        newEvent[RequestFinishedEvent],
	"approval":                newEvent[ApprovalEvent],
	"usage":                   newEvent[UsageEvent],
	"prompt_withdrawn":        newEvent[PromptWithdrawnEvent],
	"turn_finished":           newEvent[TurnFinishedEvent],
	"error":                   newEvent[ErrorEvent],
	"restarting":              newEvent[RestartingEvent],
	"restarted":               newUnitEvent[RestartedEvent],
	"state":                   newEvent[StateEvent],
}
