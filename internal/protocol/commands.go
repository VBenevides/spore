package protocol

// Command is the method and parameters of one request.
type Command interface{ Method() string }

// InitializeCommand is the "initialize" request.
type InitializeCommand struct {
	Version uint32 `json:"version"`
}

// Method returns "initialize".
func (InitializeCommand) Method() string { return "initialize" }

// PromptCommand is the "prompt" request.
type PromptCommand struct {
	Text        string   `json:"text"`
	Attachments []string `json:"attachments,omitempty" wire:"default"`
}

// Method returns "prompt".
func (PromptCommand) Method() string { return "prompt" }

// BtwCommand is the "btw" request.
type BtwCommand struct {
	Text    string  `json:"text"`
	Session *string `json:"session,omitzero"`
}

// Method returns "btw".
func (BtwCommand) Method() string { return "btw" }

// RequestCommand is the "request" request.
type RequestCommand struct {
	Text string `json:"text"`
}

// Method returns "request".
func (RequestCommand) Method() string { return "request" }

// ExecCommand is the "exec" request.
type ExecCommand struct {
	Command string `json:"command"`
}

// Method returns "exec".
func (ExecCommand) Method() string { return "exec" }

// CancelCommand is the "cancel" request.
type CancelCommand struct{}

// Method returns "cancel".
func (CancelCommand) Method() string { return "cancel" }

// CompactCommand is the "compact" request.
type CompactCommand struct{}

// Method returns "compact".
func (CompactCommand) Method() string { return "compact" }

// GoalStatusCommand is the "goal_status" request.
type GoalStatusCommand struct{}

// Method returns "goal_status".
func (GoalStatusCommand) Method() string { return "goal_status" }

// GoalSetCommand is the "goal_set" request.
type GoalSetCommand struct {
	Objective string `json:"objective"`
}

// Method returns "goal_set".
func (GoalSetCommand) Method() string { return "goal_set" }

// GoalClearCommand is the "goal_clear" request.
type GoalClearCommand struct{}

// Method returns "goal_clear".
func (GoalClearCommand) Method() string { return "goal_clear" }

// GoalListCommand is the "goal_list" request.
type GoalListCommand struct{}

// Method returns "goal_list".
func (GoalListCommand) Method() string { return "goal_list" }

// PermissionListCommand is the "permission_list" request.
type PermissionListCommand struct{}

// Method returns "permission_list".
func (PermissionListCommand) Method() string { return "permission_list" }

// PermissionEditCommand is the "permission_edit" request.
type PermissionEditCommand struct {
	List     string  `json:"list"`
	Action   string  `json:"action"`
	Index    *uint   `json:"index,omitzero"`
	Value    *string `json:"value,omitzero"`
	Revision *uint64 `json:"revision,omitzero"`
}

// Method returns "permission_edit".
func (PermissionEditCommand) Method() string { return "permission_edit" }

// GoalSaveCommand is the "goal_save" request.
type GoalSaveCommand struct {
	Name string `json:"name"`
}

// Method returns "goal_save".
func (GoalSaveCommand) Method() string { return "goal_save" }

// GoalSelectCommand is the "goal_select" request.
type GoalSelectCommand struct {
	Name string `json:"name"`
}

// Method returns "goal_select".
func (GoalSelectCommand) Method() string { return "goal_select" }

// GoalUpdateCommand is the "goal_update" request.
type GoalUpdateCommand struct {
	Name      string `json:"name"`
	Objective string `json:"objective"`
}

// Method returns "goal_update".
func (GoalUpdateCommand) Method() string { return "goal_update" }

// GoalDeleteCommand is the "goal_delete" request.
type GoalDeleteCommand struct {
	Name string `json:"name"`
}

// Method returns "goal_delete".
func (GoalDeleteCommand) Method() string { return "goal_delete" }

// GoalResumeCommand is the "goal_resume" request.
type GoalResumeCommand struct{}

// Method returns "goal_resume".
func (GoalResumeCommand) Method() string { return "goal_resume" }

// GoalPauseCommand is the "goal_pause" request.
type GoalPauseCommand struct{}

// Method returns "goal_pause".
func (GoalPauseCommand) Method() string { return "goal_pause" }

// JobCancelCommand is the "job_cancel" request.
type JobCancelCommand struct {
	Session string `json:"session"`
	ID      string `json:"id"`
}

// Method returns "job_cancel".
func (JobCancelCommand) Method() string { return "job_cancel" }

// StatsCommand is the "stats" request.
type StatsCommand struct{}

// Method returns "stats".
func (StatsCommand) Method() string { return "stats" }

// StateCommand is the "state" request.
type StateCommand struct{}

// Method returns "state".
func (StateCommand) Method() string { return "state" }

// NewSessionCommand is the "new_session" request.
type NewSessionCommand struct{}

// Method returns "new_session".
func (NewSessionCommand) Method() string { return "new_session" }

// ResumeCommand is the "resume" request.
type ResumeCommand struct {
	Session string `json:"session"`
}

// Method returns "resume".
func (ResumeCommand) Method() string { return "resume" }

// BranchSessionCommand is the "branch_session" request.
type BranchSessionCommand struct {
	Session string  `json:"session"`
	Page    uint64  `json:"page"`
	Name    *string `json:"name,omitzero"`
}

// Method returns "branch_session".
func (BranchSessionCommand) Method() string { return "branch_session" }

// RewindSessionCommand is the "rewind_session" request.
type RewindSessionCommand struct {
	Session string `json:"session"`
	Page    uint64 `json:"page"`
}

// Method returns "rewind_session".
func (RewindSessionCommand) Method() string { return "rewind_session" }

// SessionTreeCommand is the "session_tree" request.
type SessionTreeCommand struct {
	Session string `json:"session"`
}

// Method returns "session_tree".
func (SessionTreeCommand) Method() string { return "session_tree" }

// ListSessionsCommand is the "list_sessions" request.
type ListSessionsCommand struct{}

// Method returns "list_sessions".
func (ListSessionsCommand) Method() string { return "list_sessions" }

// DeleteSessionCommand is the "delete_session" request.
type DeleteSessionCommand struct {
	Session string  `json:"session"`
	Target  *string `json:"target,omitzero"`
}

// Method returns "delete_session".
func (DeleteSessionCommand) Method() string { return "delete_session" }

// ListSessionTrashCommand is the "list_session_trash" request.
type ListSessionTrashCommand struct{}

// Method returns "list_session_trash".
func (ListSessionTrashCommand) Method() string { return "list_session_trash" }

// RestoreSessionCommand is the "restore_session" request.
type RestoreSessionCommand struct {
	Session string `json:"session"`
}

// Method returns "restore_session".
func (RestoreSessionCommand) Method() string { return "restore_session" }

// JobsCommand is the "jobs" request.
type JobsCommand struct {
	Session string `json:"session"`
}

// Method returns "jobs".
func (JobsCommand) Method() string { return "jobs" }

// ListJobsCommand is the "list_jobs" request.
type ListJobsCommand struct {
	Session *string `json:"session,omitzero"`
}

// Method returns "list_jobs".
func (ListJobsCommand) Method() string { return "list_jobs" }

// JobOutputCommand is the "job_output" request.
type JobOutputCommand struct {
	Session string `json:"session"`
	ID      string `json:"id"`
}

// Method returns "job_output".
func (JobOutputCommand) Method() string { return "job_output" }

// ListAgentsCommand is the "list_agents" request.
type ListAgentsCommand struct {
	Session *string `json:"session,omitzero"`
}

// Method returns "list_agents".
func (ListAgentsCommand) Method() string { return "list_agents" }

// AgentDetailCommand is the "agent_detail" request.
type AgentDetailCommand struct {
	Session string `json:"session"`
	Agent   string `json:"agent"`
}

// Method returns "agent_detail".
func (AgentDetailCommand) Method() string { return "agent_detail" }

// AnswerQuestionCommand is the "answer_question" request.
type AnswerQuestionCommand struct {
	QuestionAnswer
}

// Method returns "answer_question".
func (AnswerQuestionCommand) Method() string { return "answer_question" }

// ApproveToolCommand is the "approve_tool" request.
type ApproveToolCommand struct {
	Session  string `json:"session"`
	ID       string `json:"id"`
	Digest   string `json:"digest"`
	Allow    bool   `json:"allow"`
	Remember bool   `json:"remember" wire:"default"`
}

// Method returns "approve_tool".
func (ApproveToolCommand) Method() string { return "approve_tool" }

// ReadTasksCommand is the "read_tasks" request.
type ReadTasksCommand struct {
	Session string `json:"session"`
}

// Method returns "read_tasks".
func (ReadTasksCommand) Method() string { return "read_tasks" }

// UpdateTasksCommand is the "update_tasks" request.
type UpdateTasksCommand struct {
	TaskUpdate
}

// Method returns "update_tasks".
func (UpdateTasksCommand) Method() string { return "update_tasks" }

// SteerCommand is the "steer" request.
type SteerCommand struct {
	SteeringInput
}

// Method returns "steer".
func (SteerCommand) Method() string { return "steer" }

// ListModelsCommand is the "list_models" request.
type ListModelsCommand struct{}

// Method returns "list_models".
func (ListModelsCommand) Method() string { return "list_models" }

// ListAccountsCommand is the "list_accounts" request.
type ListAccountsCommand struct {
	Provider *string `json:"provider,omitzero"`
}

// Method returns "list_accounts".
func (ListAccountsCommand) Method() string { return "list_accounts" }

// UsageCommand is the "usage" request.
type UsageCommand struct{}

// Method returns "usage".
func (UsageCommand) Method() string { return "usage" }

// SetAdhdCommand is the "set_adhd" request.
type SetAdhdCommand struct {
	Enabled bool `json:"enabled"`
}

// Method returns "set_adhd".
func (SetAdhdCommand) Method() string { return "set_adhd" }

// SetModeCommand is the "set_mode" request.
type SetModeCommand struct {
	Mode string `json:"mode"`
}

// Method returns "set_mode".
func (SetModeCommand) Method() string { return "set_mode" }

// SetYoloCommand is the "set_yolo" request.
type SetYoloCommand struct {
	On *bool `json:"on,omitzero"`
}

// Method returns "set_yolo".
func (SetYoloCommand) Method() string { return "set_yolo" }

// SetApprovalPolicyCommand is the "set_approval_policy" request.
type SetApprovalPolicyCommand struct {
	Mode *string `json:"mode,omitzero"`
}

// Method returns "set_approval_policy".
func (SetApprovalPolicyCommand) Method() string { return "set_approval_policy" }

// SetSandboxCommand is the "set_sandbox" request.
type SetSandboxCommand struct {
	Backend *string `json:"backend,omitzero"`
	Reset   bool    `json:"reset" wire:"default"`
}

// Method returns "set_sandbox".
func (SetSandboxCommand) Method() string { return "set_sandbox" }

// ApprovalProfileCommand is the "approval_profile" request.
type ApprovalProfileCommand struct{}

// Method returns "approval_profile".
func (ApprovalProfileCommand) Method() string { return "approval_profile" }

// SetDelegationCommand is the "set_delegation" request.
type SetDelegationCommand struct {
	Enabled *bool `json:"enabled,omitzero"`
}

// Method returns "set_delegation".
func (SetDelegationCommand) Method() string { return "set_delegation" }

// SetFallbackCommand is the "set_fallback" request.
type SetFallbackCommand struct {
	Route *string `json:"route,omitzero"`
}

// Method returns "set_fallback".
func (SetFallbackCommand) Method() string { return "set_fallback" }

// SelectAccountCommand is the "select_account" request.
type SelectAccountCommand struct {
	Provider  string `json:"provider"`
	AccountID string `json:"account_id"`
}

// Method returns "select_account".
func (SelectAccountCommand) Method() string { return "select_account" }

// LogoutAccountCommand is the "logout_account" request.
type LogoutAccountCommand struct {
	Provider  string `json:"provider"`
	AccountID string `json:"account_id"`
}

// Method returns "logout_account".
func (LogoutAccountCommand) Method() string { return "logout_account" }

// MoveAccountCommand is the "move_account" request.
type MoveAccountCommand struct {
	Provider  string `json:"provider"`
	AccountID string `json:"account_id"`
	Delta     int8   `json:"delta"`
}

// Method returns "move_account".
func (MoveAccountCommand) Method() string { return "move_account" }

// GetSettingsCommand is the "get_settings" request.
type GetSettingsCommand struct{}

// Method returns "get_settings".
func (GetSettingsCommand) Method() string { return "get_settings" }

// InstallExtensionCommand is the "install_extension" request.
type InstallExtensionCommand struct {
	Name string `json:"name"`
}

// Method returns "install_extension".
func (InstallExtensionCommand) Method() string { return "install_extension" }

// CleanStorageCommand is the "clean_storage" request.
type CleanStorageCommand struct{}

// Method returns "clean_storage".
func (CleanStorageCommand) Method() string { return "clean_storage" }

// APIProxyCommand is the "api_proxy" request.
type APIProxyCommand struct{ Action ProxyAction }

// Method returns "api_proxy".
func (APIProxyCommand) Method() string { return "api_proxy" }

// ReadInteractionCommand is the "read_interaction" request.
type ReadInteractionCommand struct {
	Index     *uint   `json:"index"`
	Direction int8    `json:"direction"`
	Offset    uint    `json:"offset"`
	Tail      bool    `json:"tail" wire:"default"`
	Session   *string `json:"session,omitzero"`
}

// Method returns "read_interaction".
func (ReadInteractionCommand) Method() string { return "read_interaction" }

// ApplySettingsCommand is the "apply_settings" request.
type ApplySettingsCommand struct{ Update SettingsUpdate }

// Method returns "apply_settings".
func (ApplySettingsCommand) Method() string { return "apply_settings" }

// SetFavoriteCommand is the "set_favorite" request.
type SetFavoriteCommand struct {
	FavoriteUpdate
}

// Method returns "set_favorite".
func (SetFavoriteCommand) Method() string { return "set_favorite" }

// ReadFavoriteCommand is the "read_favorite" request.
type ReadFavoriteCommand struct {
	Session   string  `json:"session"`
	PromptID  *uint64 `json:"prompt_id"`
	Direction int8    `json:"direction"`
}

// Method returns "read_favorite".
func (ReadFavoriteCommand) Method() string { return "read_favorite" }

// AddModelCommand is the "add_model" request.
type AddModelCommand struct {
	Provider string `json:"provider"`
	Model    string `json:"model"`
}

// Method returns "add_model".
func (AddModelCommand) Method() string { return "add_model" }

// RemoveModelCommand is the "remove_model" request.
type RemoveModelCommand struct {
	Provider string `json:"provider"`
	Model    string `json:"model"`
}

// Method returns "remove_model".
func (RemoveModelCommand) Method() string { return "remove_model" }

// SelectModelCommand is the "select_model" request.
type SelectModelCommand struct {
	Provider string `json:"provider"`
	Model    string `json:"model"`
}

// Method returns "select_model".
func (SelectModelCommand) Method() string { return "select_model" }

// SetThinkingCommand is the "set_thinking" request.
type SetThinkingCommand struct {
	Effort *string `json:"effort"`
}

// Method returns "set_thinking".
func (SetThinkingCommand) Method() string { return "set_thinking" }

// LoginCommand is the "login" request.
type LoginCommand struct {
	Provider string `json:"provider"`
}

// Method returns "login".
func (LoginCommand) Method() string { return "login" }

// LoginCompleteCommand is the "login_complete" request.
type LoginCompleteCommand struct {
	Input SensitiveInput `json:"input"`
}

// Method returns "login_complete".
func (LoginCompleteCommand) Method() string { return "login_complete" }

// LoginEndpointCommand is the "login_endpoint" request.
type LoginEndpointCommand struct {
	Name string         `json:"name"`
	URL  string         `json:"url"`
	Key  SensitiveInput `json:"key"`
}

// Method returns "login_endpoint".
func (LoginEndpointCommand) Method() string { return "login_endpoint" }

// LoginCancelCommand is the "login_cancel" request.
type LoginCancelCommand struct{}

// Method returns "login_cancel".
func (LoginCancelCommand) Method() string { return "login_cancel" }

// ApproveCommand is the "approve" request.
type ApproveCommand struct {
	ApprovalID string `json:"approval_id"`
	Allow      bool   `json:"allow"`
}

// Method returns "approve".
func (ApproveCommand) Method() string { return "approve" }

// ShutdownCommand is the "shutdown" request.
type ShutdownCommand struct{}

// Method returns "shutdown".
func (ShutdownCommand) Method() string { return "shutdown" }

var commands = map[string]func() commandDecoder{
	"initialize":          newCommand[InitializeCommand],
	"prompt":              newCommand[PromptCommand],
	"btw":                 newCommand[BtwCommand],
	"request":             newCommand[RequestCommand],
	"exec":                newCommand[ExecCommand],
	"cancel":              newUnit[CancelCommand],
	"compact":             newUnit[CompactCommand],
	"goal_status":         newUnit[GoalStatusCommand],
	"goal_set":            newCommand[GoalSetCommand],
	"goal_clear":          newUnit[GoalClearCommand],
	"goal_list":           newUnit[GoalListCommand],
	"permission_list":     newUnit[PermissionListCommand],
	"permission_edit":     newCommand[PermissionEditCommand],
	"goal_save":           newCommand[GoalSaveCommand],
	"goal_select":         newCommand[GoalSelectCommand],
	"goal_update":         newCommand[GoalUpdateCommand],
	"goal_delete":         newCommand[GoalDeleteCommand],
	"goal_resume":         newUnit[GoalResumeCommand],
	"goal_pause":          newUnit[GoalPauseCommand],
	"job_cancel":          newCommand[JobCancelCommand],
	"stats":               newUnit[StatsCommand],
	"state":               newUnit[StateCommand],
	"new_session":         newUnit[NewSessionCommand],
	"resume":              newCommand[ResumeCommand],
	"branch_session":      newCommand[BranchSessionCommand],
	"rewind_session":      newCommand[RewindSessionCommand],
	"session_tree":        newCommand[SessionTreeCommand],
	"list_sessions":       newUnit[ListSessionsCommand],
	"delete_session":      newCommand[DeleteSessionCommand],
	"list_session_trash":  newUnit[ListSessionTrashCommand],
	"restore_session":     newCommand[RestoreSessionCommand],
	"jobs":                newCommand[JobsCommand],
	"list_jobs":           newCommand[ListJobsCommand],
	"job_output":          newCommand[JobOutputCommand],
	"list_agents":         newCommand[ListAgentsCommand],
	"agent_detail":        newCommand[AgentDetailCommand],
	"answer_question":     newCommand[AnswerQuestionCommand],
	"approve_tool":        newCommand[ApproveToolCommand],
	"read_tasks":          newCommand[ReadTasksCommand],
	"update_tasks":        newCommand[UpdateTasksCommand],
	"steer":               newCommand[SteerCommand],
	"list_models":         newUnit[ListModelsCommand],
	"list_accounts":       newCommand[ListAccountsCommand],
	"usage":               newUnit[UsageCommand],
	"set_adhd":            newCommand[SetAdhdCommand],
	"set_mode":            newCommand[SetModeCommand],
	"set_yolo":            newCommand[SetYoloCommand],
	"set_approval_policy": newCommand[SetApprovalPolicyCommand],
	"set_sandbox":         newCommand[SetSandboxCommand],
	"approval_profile":    newUnit[ApprovalProfileCommand],
	"set_delegation":      newCommand[SetDelegationCommand],
	"set_fallback":        newCommand[SetFallbackCommand],
	"select_account":      newCommand[SelectAccountCommand],
	"logout_account":      newCommand[LogoutAccountCommand],
	"move_account":        newCommand[MoveAccountCommand],
	"get_settings":        newUnit[GetSettingsCommand],
	"install_extension":   newCommand[InstallExtensionCommand],
	"clean_storage":       newUnit[CleanStorageCommand],
	"api_proxy":           newCommand[APIProxyCommand],
	"read_interaction":    newCommand[ReadInteractionCommand],
	"apply_settings":      newCommand[ApplySettingsCommand],
	"set_favorite":        newCommand[SetFavoriteCommand],
	"read_favorite":       newCommand[ReadFavoriteCommand],
	"add_model":           newCommand[AddModelCommand],
	"remove_model":        newCommand[RemoveModelCommand],
	"select_model":        newCommand[SelectModelCommand],
	"set_thinking":        newCommand[SetThinkingCommand],
	"login":               newCommand[LoginCommand],
	"login_complete":      newCommand[LoginCompleteCommand],
	"login_endpoint":      newCommand[LoginEndpointCommand],
	"login_cancel":        newUnit[LoginCancelCommand],
	"approve":             newCommand[ApproveCommand],
	"shutdown":            newUnit[ShutdownCommand],
}
