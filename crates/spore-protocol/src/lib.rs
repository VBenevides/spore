//! Versioned wire contracts for Spore clients.

pub mod api_proxy;
pub mod extensions;
/// Display-only write/edit preview rendering shared by clients. These helpers
/// never produce wire data.
pub mod preview;
pub mod providers;
pub mod settings;
pub mod tasks;
pub mod timer;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub const VERSION: u32 = 1;
pub const EVENT_QUEUE_CAPACITY: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid protocol request: {0}")]
    Invalid(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: String,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Command {
    Initialize {
        version: u32,
    },
    Prompt {
        text: String,
        /// Workspace-relative or read-only-root image paths. The server enforces the policy.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    /// Ask a detached side question that is not part of the session transcript.
    Btw {
        text: String,
        /// Continue this detached session instead of opening a new one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// Generate a detached FEAT/BUG request document outside the transcript.
    Request {
        text: String,
    },
    /// Run a shell command through the active agent's execution policy.
    Exec {
        command: String,
    },
    Cancel,
    Compact,
    GoalStatus,
    GoalSet {
        objective: String,
    },
    GoalClear,
    GoalList,
    /// Read the four path lists for the settings submenu.
    PermissionList,
    /// Add, update, delete, or reset one row of one list.
    PermissionEdit {
        list: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    /// Save the active session goal as a reusable template.
    GoalSave {
        name: String,
    },
    /// Start a goal from a named template.
    GoalSelect {
        name: String,
    },
    /// Replace the objective text of one custom template.
    GoalUpdate {
        name: String,
        objective: String,
    },
    /// Delete one custom template. Built-ins are refused by the host.
    GoalDelete {
        name: String,
    },
    /// Continue an unfinished goal, subject to safety and budget checks.
    /// Send "Continue your goal" when idle,
    /// or use the current running turn.
    GoalResume,
    /// Stop starting new goal turns until `/goal resume`. A running turn
    /// finishes; the goal does not continue after it.
    GoalPause,
    /// Cancel one running job in the active session. Its completion message
    /// tells the agent that the user stopped it.
    JobCancel {
        session: String,
        id: String,
    },
    /// Memory report for this instance: this process, the journal, and the
    /// retained records.
    Stats,
    State,
    NewSession,
    Resume {
        session: String,
    },
    /// Fork a session at a 1-based display page boundary and switch to it.
    BranchSession {
        session: String,
        page: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Fork at an earlier page and switch to the new branch; the source remains.
    RewindSession {
        session: String,
        page: u64,
    },
    /// Bounded page/branch metadata for the session tree overlay.
    SessionTree {
        session: String,
    },
    ListSessions,
    /// Soft-delete a session. `session` guards the current client identity.
    /// An omitted target deletes the current session and starts a fresh one.
    DeleteSession {
        session: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    /// List this project's sessions still inside the seven-day restore window.
    ListSessionTrash,
    /// Restore to the resume list without switching the active session.
    RestoreSession {
        session: String,
    },
    Jobs {
        session: String,
    },
    /// List saved job entries across sessions, or only one explicit session.
    ListJobs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// Read the saved stdout and stderr of one job in any session.
    JobOutput {
        session: String,
        id: String,
    },
    /// List delegated agent summaries across sessions, or only one explicit session.
    ListAgents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// Read one delegated agent summary and its observable activity transcript.
    AgentDetail {
        session: String,
        agent: String,
    },
    AnswerQuestion(QuestionAnswer),
    ApproveTool {
        session: String,
        id: String,
        digest: String,
        allow: bool,
        #[serde(default)]
        remember: bool,
    },
    ReadTasks {
        session: String,
    },
    UpdateTasks(tasks::Update),
    Steer(SteeringInput),
    ListModels,
    ListAccounts {
        /// Omit to list every provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    /// All-account quota dashboard. Fetches provider windows and local usage.
    Usage,
    /// Toggle ADHD-friendly presentation rules for subsequent turns.
    SetAdhd {
        enabled: bool,
    },
    /// Set the live ASK/ACT tool mode.
    SetMode {
        mode: String,
    },
    /// Switch this session into or out of YOLO. The change is session only.
    SetYolo {
        /// None flips the current latch, so a client that does not track it
        /// can still switch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
    },
    SetApprovalPolicy {
        /// None reads the current mode.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    /// Set or clear the sandbox backend of the current session. The running
    /// backend keeps its environment, so the choice binds the next session or
    /// resume.
    SetSandbox {
        /// None reads the current backend.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backend: Option<String>,
        /// True removes the stored choice, so the configured backend applies.
        #[serde(default)]
        reset: bool,
    },
    /// Read the stored shell-command profile shared by all sessions.
    ApprovalProfile,
    /// Toggle delegated sub-agents. `None` toggles the current state.
    SetDelegation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
    /// Set or clear the fallback route (`provider/model`).
    SetFallback {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    SelectAccount {
        provider: String,
        account_id: String,
    },
    LogoutAccount {
        provider: String,
        account_id: String,
    },
    /// Move one account up (`delta` -1) or down (`delta` 1) in its provider
    /// priority order.
    MoveAccount {
        provider: String,
        account_id: String,
        delta: i8,
    },
    GetSettings,
    /// Install one executable from the closed catalog through the trusted UI.
    InstallExtension {
        name: String,
    },
    /// Delete idle sessions and prune archived tool output text now. The
    /// automatic pass runs when the server starts.
    CleanStorage,
    ApiProxy(api_proxy::Action),
    ReadInteraction {
        index: Option<usize>,
        direction: i8,
        offset: usize,
        #[serde(default)]
        tail: bool,
        /// Session that owns the page. `None` reads the session the turn owns;
        /// naming another session reads a page an independent agent writes there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    ApplySettings(settings::Update),
    SetFavorite(FavoriteUpdate),
    ReadFavorite {
        session: String,
        prompt_id: Option<u64>,
        direction: i8,
    },
    AddModel {
        provider: String,
        model: String,
    },
    /// Remove one explicitly added provider/model pair from the workspace catalog.
    RemoveModel {
        provider: String,
        model: String,
    },
    SelectModel {
        provider: String,
        model: String,
    },
    SetThinking {
        effort: Option<String>,
    },
    Login {
        provider: String,
    },
    LoginComplete {
        input: SensitiveInput,
    },
    LoginCancel,
    Approve {
        approval_id: String,
        allow: bool,
    },
    Shutdown,
}

/// Every wire method of [`Command`]. Keep this in step with the enum. The
/// server classification test fails when a method is missing here or listed
/// twice, so a new variant cannot escape the contract.
pub const ALL_COMMAND_METHODS: &[&str] = &[
    "initialize",
    "prompt",
    "btw",
    "request",
    "exec",
    "cancel",
    "compact",
    "goal_status",
    "goal_set",
    "goal_clear",
    "goal_resume",
    "goal_pause",
    "goal_list",
    "goal_save",
    "goal_select",
    "goal_update",
    "goal_delete",
    "state",
    "new_session",
    "resume",
    "branch_session",
    "rewind_session",
    "session_tree",
    "list_sessions",
    "delete_session",
    "list_session_trash",
    "restore_session",
    "jobs",
    "list_jobs",
    "job_output",
    "job_cancel",
    "list_agents",
    "agent_detail",
    "answer_question",
    "approve_tool",
    "read_tasks",
    "update_tasks",
    "steer",
    "list_models",
    "list_accounts",
    "usage",
    "set_adhd",
    "set_mode",
    "set_yolo",
    "set_approval_policy",
    "set_sandbox",
    "set_delegation",
    "set_fallback",
    "select_account",
    "logout_account",
    "move_account",
    "get_settings",
    "clean_storage",
    "api_proxy",
    "read_interaction",
    "apply_settings",
    "set_favorite",
    "read_favorite",
    "add_model",
    "remove_model",
    "select_model",
    "set_thinking",
    "login",
    "login_complete",
    "login_cancel",
    "approve",
    "shutdown",
];

/// User-entered authentication input. Debug output must never reveal it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SensitiveInput(String);
impl SensitiveInput {
    pub fn new(input: String) -> Self {
        Self(input)
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for SensitiveInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Authentication method behind an account. It carries no credential material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    #[serde(rename = "oauth")]
    OAuth,
    ApiKey,
}

/// Bounded, non-secret account health for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Ok,
    Quota,
    Error,
}

/// Sanitized account identity. This type never contains tokens or API keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSummary {
    pub provider: String,
    pub account_id: String,
    pub label: Option<String>,
    pub kind: AccountKind,
    pub active: bool,
    pub status: AccountStatus,
    pub remaining_percent: Option<u8>,
    pub cooldown_until: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Unix seconds of the last request that used the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
}

/// The three quota windows the dashboard renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaRange {
    FiveHour,
    Weekly,
    Monthly,
}

/// One provider quota window. `remaining_percent` is what is left, not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub remaining_percent: u8,
    /// Unix seconds; 0 means unknown.
    pub resets_at: u64,
}

/// Provider-specific quota windows. Missing windows are not applicable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountQuota {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<QuotaWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly: Option<QuotaWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly: Option<QuotaWindow>,
}

impl AccountQuota {
    pub fn window(&self, window: QuotaRange) -> Option<QuotaWindow> {
        match window {
            QuotaRange::FiveHour => self.five_hour,
            QuotaRange::Weekly => self.weekly,
            QuotaRange::Monthly => self.monthly,
        }
    }
}

/// Bounded local usage for the expanded dashboard rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageStats {
    pub interactions: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Local history recorded by this client, not provider billing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalUsage {
    pub seven_days: UsageStats,
    pub thirty_days: UsageStats,
}

/// Dashboard row. Unlike [`AccountSummary`], it includes quota windows and
/// local usage; it still never carries credential material.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageAccount {
    pub provider: String,
    pub account_id: String,
    pub label: Option<String>,
    pub kind: AccountKind,
    pub active: bool,
    pub status: AccountStatus,
    pub cooldown_until: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    pub quota: AccountQuota,
    /// Short reason why the provider quota could not be fetched. A row with
    /// no windows and an error is unavailable, not a provider with no windows.
    /// Never carries a token, body, or full account id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_error: Option<String>,
    pub local: LocalUsage,
}

fn valid_provider(provider: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= 64
        && provider
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub fn decode_request(frame: &[u8]) -> Result<Request, ProtocolError> {
    let request: Request = serde_json::from_slice(frame)?;
    if request.jsonrpc != "2.0" || request.id.is_empty() || request.id.len() > 128 {
        return Err(ProtocolError::Invalid(
            "expected JSON-RPC 2.0 and a bounded string id".into(),
        ));
    }
    if let Command::Initialize { version } = request.command
        && version != VERSION
    {
        return Err(ProtocolError::Invalid(format!(
            "unsupported protocol version {version}"
        )));
    }
    if let Command::ApplySettings(update) = &request.command {
        update
            .validate()
            .map_err(|e| ProtocolError::Invalid(e.into()))?;
    }
    if let Command::InstallExtension { name } = &request.command
        && !extensions::NAMES.contains(&name.as_str())
    {
        return Err(ProtocolError::Invalid("unknown extension".into()));
    }
    validate_input_command(&request.command)?;
    validate_listing_command(&request.command)?;
    validate_route_command(&request.command)?;
    Ok(request)
}
fn validate_input_command(command: &Command) -> Result<(), ProtocolError> {
    match command {
        Command::Exec { command }
            if command.trim().is_empty() || command.len() > 16_384 || command.contains('\0') =>
        {
            return Err(ProtocolError::Invalid("invalid exec command".into()));
        }
        Command::Btw { text, .. }
            if text.trim().is_empty() || text.len() > 262_144 || text.contains('\0') =>
        {
            return Err(ProtocolError::Invalid("invalid btw text".into()));
        }
        Command::Btw {
            session: Some(session),
            ..
        } if !valid_display_session(session) => {
            return Err(ProtocolError::Invalid(
                "invalid btw session identity".into(),
            ));
        }
        Command::Request { text }
            if text.trim().is_empty() || text.len() > 262_144 || text.contains('\0') =>
        {
            return Err(ProtocolError::Invalid("invalid request text".into()));
        }
        Command::ReadTasks { session } if !valid_display_session(session) => {
            return Err(ProtocolError::Invalid(
                "invalid task session identity".into(),
            ));
        }
        Command::Steer(input) => {
            input.validate()?;
        }
        Command::UpdateTasks(update) => {
            update.validate()?;
        }
        Command::ApproveTool {
            session,
            id,
            digest,
            ..
        } => {
            if !valid_display_session(session)
                || id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || digest.len() != 64
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(ProtocolError::Invalid(
                    "invalid tool approval identity".into(),
                ));
            }
        }
        Command::AnswerQuestion(answer) => {
            answer.validate()?;
        }
        _ => {}
    }
    Ok(())
}
fn validate_listing_command(command: &Command) -> Result<(), ProtocolError> {
    match command {
        Command::Jobs { session } if !valid_display_session(session) => {
            return Err(ProtocolError::Invalid(
                "invalid job session identity".into(),
            ));
        }
        Command::ListJobs { session } | Command::ListAgents { session }
            if session
                .as_deref()
                .is_some_and(|session| !valid_display_session(session)) =>
        {
            return Err(ProtocolError::Invalid(
                "invalid listed session identity".into(),
            ));
        }
        Command::JobOutput { session, id }
            if !valid_display_session(session) || !valid_display_session(id) =>
        {
            return Err(ProtocolError::Invalid("invalid job output identity".into()));
        }
        Command::JobCancel { session, id }
            if !valid_display_session(session) || !valid_display_session(id) =>
        {
            return Err(ProtocolError::Invalid("invalid job cancel identity".into()));
        }
        Command::AgentDetail { session, agent }
            if !valid_display_session(session) || !valid_display_session(agent) =>
        {
            return Err(ProtocolError::Invalid(
                "invalid agent detail identity".into(),
            ));
        }
        Command::SetFavorite(update)
            if !valid_display_session(&update.session) || update.prompt_id == 0 =>
        {
            return Err(ProtocolError::Invalid("invalid favorite identity".into()));
        }
        Command::BranchSession {
            session,
            page,
            name,
        } if !valid_display_session(session)
            || *page == 0
            || name.as_deref().is_some_and(|name| !valid_label(name)) =>
        {
            return Err(ProtocolError::Invalid("invalid branch request".into()));
        }
        Command::RewindSession { session, page }
            if !valid_display_session(session) || *page == 0 =>
        {
            return Err(ProtocolError::Invalid("invalid rewind request".into()));
        }
        Command::DeleteSession { session, target }
            if !valid_display_session(session)
                || target
                    .as_deref()
                    .is_some_and(|id| !valid_display_session(id)) =>
        {
            return Err(ProtocolError::Invalid(
                "invalid trash session identity".into(),
            ));
        }
        Command::RestoreSession { session } if !valid_display_session(session) => {
            return Err(ProtocolError::Invalid(
                "invalid trash session identity".into(),
            ));
        }
        Command::SessionTree { session } if !valid_display_session(session) => {
            return Err(ProtocolError::Invalid(
                "invalid session tree identity".into(),
            ));
        }
        Command::ReadFavorite {
            session,
            prompt_id,
            direction,
        } if !valid_display_session(session)
            || *prompt_id == Some(0)
            || !matches!(*direction, -1 | 1) =>
        {
            return Err(ProtocolError::Invalid("invalid favorite query".into()));
        }
        _ => {}
    }
    Ok(())
}
/// Backend names the configuration accepts.
fn spore_backend_name_is_valid(name: &str) -> bool {
    matches!(name, "none" | "bubblewrap" | "docker" | "podman")
}

fn validate_route_command(command: &Command) -> Result<(), ProtocolError> {
    match command {
        Command::SetMode { mode } if !matches!(mode.as_str(), "ask" | "act") => {
            return Err(ProtocolError::Invalid("invalid tool mode".into()));
        }
        Command::SetSandbox { backend, reset }
            if backend
                .as_deref()
                .is_some_and(|backend| !spore_backend_name_is_valid(backend))
                || (*reset && backend.is_some()) =>
        {
            return Err(ProtocolError::Invalid("invalid sandbox backend".into()));
        }
        Command::SetFallback { route }
            if route.as_deref().is_some_and(|route| {
                route.is_empty()
                    || route.len() > 512
                    || route.chars().any(char::is_control)
                    || !route
                        .split_once('/')
                        .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
            }) =>
        {
            return Err(ProtocolError::Invalid("invalid fallback route".into()));
        }
        Command::ListAccounts { provider }
            if provider
                .as_deref()
                .is_some_and(|provider| !valid_provider(provider)) =>
        {
            return Err(ProtocolError::Invalid("invalid account provider".into()));
        }
        Command::SelectAccount {
            provider,
            account_id,
        }
        | Command::LogoutAccount {
            provider,
            account_id,
        }
        | Command::MoveAccount {
            provider,
            account_id,
            ..
        } if !valid_provider(provider) || !valid_account_id(account_id) => {
            return Err(ProtocolError::Invalid("invalid account identity".into()));
        }
        Command::MoveAccount { delta, .. } if !matches!(delta, -1 | 1) => {
            return Err(ProtocolError::Invalid("invalid account move".into()));
        }
        _ => {}
    }
    Ok(())
}
fn valid_label(label: &str) -> bool {
    let label = label.trim();
    !label.is_empty()
        && label.chars().count() <= 80
        && !label
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
}

pub fn valid_display_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 80
        && session
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FavoriteUpdate {
    pub session: String,
    pub prompt_id: u64,
    pub favorite: bool,
}

/// Display identity. `archived: null` means that the context state is unknown.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Page {
    pub prompt_id: u64,
    pub index: usize,
    pub archived: Option<bool>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub detached: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteeringInput {
    pub session: String,
    pub turn_id: String,
    pub id: String,
    pub text: String,
}
impl SteeringInput {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !valid_display_session(&self.session)
            || self.turn_id.is_empty()
            || self.turn_id.len() > 128
            || self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            || self.text.trim().is_empty()
            || self.text.len() > 8192
        {
            return Err(ProtocolError::Invalid("invalid steering input".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub options: Vec<String>,
    pub multiple: bool,
    pub allow_custom: bool,
}
impl Question {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !valid_display_session(&self.session_id)
            || self.id.is_empty()
            || self.id.len() > 128
            || self.text.is_empty()
            || self.text.len() > 2000
            || !(1..=8).contains(&self.options.len())
            || self.options.iter().any(|option| {
                option.trim().is_empty()
                    || option.len() > 256
                    || option.chars().any(char::is_control)
            })
            || self
                .options
                .iter()
                .enumerate()
                .any(|(index, option)| self.options[..index].contains(option))
        {
            return Err(ProtocolError::Invalid("invalid structured question".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswer {
    pub question_id: String,
    pub session: String,
    pub selections: Vec<usize>,
    pub custom: Option<String>,
    pub cancel: bool,
}
impl QuestionAnswer {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !valid_display_session(&self.session)
            || self.question_id.is_empty()
            || self.question_id.len() > 128
            || self.selections.len() > 8
            || self.selections.iter().any(|index| *index >= 8)
            || self
                .selections
                .iter()
                .enumerate()
                .any(|(index, value)| self.selections[..index].contains(value))
            || self
                .custom
                .as_ref()
                .is_some_and(|text| text.trim().is_empty() || text.len() > 2000)
            || (self.cancel && (!self.selections.is_empty() || self.custom.is_some()))
        {
            return Err(ProtocolError::Invalid("invalid structured answer".into()));
        }
        Ok(())
    }
}

/// Running jobs one session may hold at once. Finished records stay for history.
pub const MAX_RUNNING_JOBS: usize = 10;

/// Running services one session may hold at once.
pub const MAX_RUNNING_SERVICES: usize = 5;

/// A job is awaited in its turn. A service runs until the session ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    #[default]
    Job,
    Service,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Succeeded,
    Failed,
    /// The harness deadline fired. A command that exits 124 by itself is Failed.
    TimedOut,
    /// The job wrote no output past the silence threshold. A service is never stalled.
    Stalled,
    /// A job that depended on a provider which ended as timed out, failed, or
    /// cancelled. The dependent never ran.
    Blocked,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSummary {
    pub session_id: String,
    pub id: String,
    /// Server turn that started the job. Empty for legacy records.
    #[serde(default)]
    pub owner_turn: String,
    #[serde(default)]
    pub kind: JobKind,
    pub status: JobStatus,
    pub sequence: u64,
    pub exit_code: Option<i32>,
    pub truncated: bool,
    pub cancellation_pending: bool,
}

/// Bounded job row for menu listings. Unlike completion summaries, this carries
/// a display command preview and wall-clock timestamps in Unix seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobEntry {
    pub session_id: String,
    pub id: String,
    #[serde(default)]
    pub kind: JobKind,
    pub status: JobStatus,
    /// Exit code of a finished process. A running row has none.
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub command: String,
    pub started_at: u64,
    pub finished_at: u64,
}

/// Bounded delegated-agent row for menu listings. It contains no workspace or
/// evidence paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSummary {
    pub session_id: String,
    pub id: String,
    pub task: String,
    pub status: String,
    pub started_at: u64,
    pub finished_at: u64,
    pub output: String,
    pub output_truncated: bool,
    pub error: Option<String>,
}

/// One observable agent activity entry. Hidden model reasoning is never persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMessage {
    pub role: String,
    pub text: String,
    pub tool: Option<String>,
    pub is_error: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub turn_id: Option<String>,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// Approval request payload. Unknown fields are kept so the wire shape can grow.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApprovalRequest {
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub tool_id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub risk: Option<String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Observable request activity. No account identifiers or provider text.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestActivity {
    WaitingForModel,
    Thinking,
    Retrying,
    SwitchingAccount,
    SwitchingModel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum EventKind {
    ToolApprovalRequested {
        request: ApprovalRequest,
    },
    SteeringApplied {
        id: String,
        text: String,
        prompt_id: u64,
    },
    SteeringRejected {
        id: String,
    },
    TasksState {
        board: tasks::Board,
    },
    QuestionState {
        session_id: String,
        question: Option<Question>,
    },
    JobsState {
        session_id: String,
        jobs: Vec<JobSummary>,
    },
    /// Sanitized account list after any account mutation.
    AccountsState {
        accounts: Vec<AccountSummary>,
    },
    JobCompleted {
        job: JobSummary,
    },
    JobStorageError {
        session_id: String,
        message: String,
    },
    /// Fixed host notice for the status/notice strip. No provider text.
    Notice {
        message: String,
    },
    /// Host-written transcript block, shown apart from model output. The text is
    /// already bounded and sanitized by the writer.
    LocalBlock {
        /// Block family. `job` uses the job-completion styling.
        kind: String,
        text: String,
    },
    TurnStarted,
    /// The model now serving the turn after an automatic switch. Clients name
    /// this route instead of the one that was configured before the turn.
    Route {
        provider: Option<String>,
        model: String,
        /// Configured slot name (primary, secondary, ...), when known.
        role: Option<String>,
        /// Thinking level the new route runs with.
        thinking: Option<String>,
        /// Context window of the route now serving the turn.
        #[serde(default)]
        context_tokens: Option<u64>,
    },
    RequestActivity {
        activity: RequestActivity,
    },
    /// Transient activity while the host generates a context summary.
    ContextCompaction {
        active: bool,
        /// Current phase: preparing, waiting, applying, or a final outcome.
        #[serde(default)]
        stage: Option<String>,
    },
    /// One completed summary attempt. Timing and usage are metadata; the event
    /// carries no transcript text or credentials.
    CompactionReport {
        elapsed_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        /// True when a prepared summary was applied without a new request.
        reused: bool,
        /// True when the bounded standalone fallback produced this summary.
        fallback: bool,
        /// True when a prepared result was discarded instead of applied.
        discarded: bool,
    },
    /// Current context size. Estimates are replaced by regular provider usage.
    ContextSize {
        tokens: u64,
        estimated: bool,
    },
    TurnElapsed {
        elapsed_ms: u64,
    },
    PageState {
        page: Page,
        total: usize,
    },
    ContextArchived {
        through: u64,
    },
    TextDelta {
        text: String,
    },
    /// Rewind the failed request attempt without removing earlier turn output.
    ResponseDiscarded {
        text_bytes: usize,
        reasoning_bytes: usize,
    },
    /// Provider-exposed reasoning text for display/trace only.
    ReasoningDelta {
        text: String,
    },
    Skill {
        name: String,
        content: String,
    },
    ToolStarted {
        id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
    },
    ToolFinished {
        id: String,
        output: String,
        is_error: bool,
    },
    /// User shell work is independent of model turns and working-state clocks.
    ExecStarted {
        id: String,
        command: String,
    },
    ExecFinished {
        id: String,
        output: String,
        is_error: bool,
    },
    ToolTiming {
        id: String,
        name: String,
        duration_ms: u64,
    },
    /// Bounded verification state. Command and state are hashes; raw
    /// arguments, output, and secrets do not enter this event.
    VerificationEvidence {
        id: String,
        tool: String,
        #[serde(default)]
        command_sha256: String,
        #[serde(default)]
        state_sha256: Option<String>,
        #[serde(default)]
        status: String,
        #[serde(default)]
        coverage: Vec<String>,
        #[serde(default)]
        coverage_complete: bool,
        #[serde(default)]
        applicability: String,
        #[serde(default)]
        prior_applicable: bool,
        #[serde(default)]
        prior_status: Option<String>,
        #[serde(default)]
        invalidated_by: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    RequestStarted {
        request_id: u64,
        purpose: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_schema_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_backend: Option<String>,
    },
    /// Numeric source sizes for one attempt, separate from authoritative usage.
    RequestComposition {
        request_id: u64,
        purpose: String,
        attempt: usize,
        sizes: BTreeMap<String, u64>,
        input_tokens: Option<u64>,
    },
    /// The request left the harness. The gap to `RequestFirstResponse` is
    /// provider queueing and generation wait, not local preparation.
    RequestSent {
        request_id: u64,
        elapsed_ms: u64,
    },
    /// Allowlisted gateway response headers and retry count for one request.
    RequestHeaders {
        request_id: u64,
        status: u16,
        retries: usize,
        headers: BTreeMap<String, String>,
    },
    RequestFirstResponse {
        request_id: u64,
        elapsed_ms: u64,
    },
    RequestFinished {
        request_id: u64,
        elapsed_ms: u64,
        #[serde(default)]
        first_response_ms: Option<u64>,
        outcome: String,
    },
    Approval {
        approval_id: String,
        tool: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cache_read_tokens: u64,
        #[serde(default)]
        cache_write_tokens: u64,
    },
    /// A prompt cancelled inside the grace window was withdrawn. It will not
    /// enter model context, and the client removes its live entries.
    PromptWithdrawn {
        prompt_id: u64,
    },
    TurnFinished {
        text: String,
        status: String,
        #[serde(default)]
        prompt_id: Option<u64>,
        #[serde(default)]
        elapsed_ms: Option<u64>,
    },
    Error {
        message: String,
    },
    /// The server is about to replace its process image so settings that are
    /// only read at launch take effect. Clients stop sending commands and wait
    /// for [`EventKind::Restarted`] before initializing again.
    Restarting {
        #[serde(default)]
        keys: Vec<String>,
    },
    /// The replacement server is serving the same streams. Clients initialize
    /// again; the session was already resumed before this event.
    Restarted,
    State {
        snapshot: StateSnapshot,
    },
}

/// Token totals for one session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
}

/// Fixed fields of a session snapshot event.
///
/// Fields that the server can send as `null`, and fields that carry nested
/// shapes, stay in `extra` so the wire shape does not change. A field of an
/// unexpected type leaves the payload in `extra` instead of failing the event.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StateSnapshot {
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub state_dir: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub approval_policy: String,
    #[serde(default)]
    pub route_role: String,
    #[serde(default)]
    pub page_count: u64,
    #[serde(default)]
    pub usage: UsageTotals,
    #[serde(default)]
    pub raw_history_bytes: u64,
    #[serde(default)]
    pub history_entries: u64,
    #[serde(default)]
    pub snapshot_truncated: bool,
    #[serde(default)]
    pub read_only_host: bool,
    #[serde(default)]
    pub mode_locked: bool,
    #[serde(default)]
    pub auto_resumed: bool,
    #[serde(default)]
    pub adhd: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl StateSnapshot {
    /// Convert a snapshot object without dropping unknown or nullable keys.
    ///
    /// A typed field of an unexpected type keeps the whole object in `extra`,
    /// so an event never fails because one field changed shape.
    pub fn from_json(value: Value) -> Self {
        match serde_json::from_value::<Self>(value.clone()) {
            Ok(snapshot) => snapshot,
            Err(_) => Self::raw(value),
        }
    }
    fn raw(value: Value) -> Self {
        let mut snapshot = Self::default();
        if let Value::Object(fields) = value {
            snapshot.extra = fields.into_iter().collect();
        }
        snapshot
    }
}

impl From<Value> for StateSnapshot {
    fn from(value: Value) -> Self {
        Self::from_json(value)
    }
}

impl From<StateSnapshot> for Value {
    fn from(value: StateSnapshot) -> Self {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }
}

pub fn result(id: &str, value: Value) -> Value {
    serde_json::json!({"jsonrpc":"2.0", "id":id, "result":value})
}
pub fn error(id: Option<&str>, code: i32, message: &str) -> Value {
    serde_json::json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}})
}
pub fn notification(event: &Event) -> Value {
    serde_json::json!({"jsonrpc":"2.0", "method":"event", "params":event})
}

pub struct RequestIds {
    ids: HashSet<String>,
    capacity: usize,
}
impl RequestIds {
    pub fn new(capacity: usize) -> Self {
        Self {
            ids: HashSet::new(),
            capacity,
        }
    }
    pub fn reserve(&mut self, id: &str) -> Result<(), ProtocolError> {
        if self.ids.contains(id) {
            return Err(ProtocolError::Invalid("duplicate request id".into()));
        }
        if self.ids.len() >= self.capacity {
            return Err(ProtocolError::Invalid(
                "request id budget exhausted; reconnect".into(),
            ));
        }
        self.ids.insert(id.to_owned());
        Ok(())
    }
}

#[derive(Default)]
pub struct Transcript {
    turns: BTreeMap<String, (String, bool)>,
}
impl Transcript {
    pub fn delta(&mut self, turn: &str, text: &str) {
        let entry = self.turns.entry(turn.to_owned()).or_default();
        if !entry.1 {
            entry.0.push_str(text);
        }
    }
    pub fn discard(&mut self, turn: &str, bytes: usize) {
        if let Some((text, false)) = self.turns.get_mut(turn) {
            let mut keep = text.len().saturating_sub(bytes);
            while !text.is_char_boundary(keep) {
                keep -= 1;
            }
            text.truncate(keep);
        }
    }
    pub fn finish(&mut self, turn: &str, text: &str) {
        self.turns.insert(turn.to_owned(), (text.to_owned(), true));
    }
    pub fn text(&self, turn: &str) -> Option<&str> {
        self.turns.get(turn).map(|entry| entry.0.as_str())
    }
    pub fn is_finished(&self, turn: &str) -> bool {
        self.turns.get(turn).is_some_and(|entry| entry.1)
    }
}
