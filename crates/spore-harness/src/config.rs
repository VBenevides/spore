use serde::{Deserialize, Serialize};
use spore_models::http::Kind;
use spore_policy::{Mode, PermissionMode};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const INVALID_CONFIGURATION: &str = "invalid configuration or unknown fields";

/// Host directories that never serve as a writable root.
pub const DANGEROUS_WRITABLE_ROOTS: [&str; 8] = [
    "/", "/etc", "/usr", "/var", "/proc", "/dev", "/boot", "/sys",
];

/// Exact user-facing failure when a turn needs a model but none is selected.
pub const NO_MODEL_SELECTED: &str =
    "No model is selected. Connect a provider with /login, then select a model with /model.";

/// Exact user-facing failure when a prompt is only the command prefix. A lone
/// slash names no command, so sending it as a message would bill a turn for it.
pub const BARE_SLASH_PROMPT: &str = "A bare / is a command prefix, not a message. Add a command name after it, or remove the slash.";

const MINIMAL_TOOLS: &[&str] = &["read", "search"];
const REVIEW_TOOLS: &[&str] = &["read", "write", "edit", "bash", "search"];
/// The pre-jobs settings-UI default tool list. Explicit configurations that
/// still use exactly this list gain managed jobs when loaded; any other
/// explicit list is left untouched.
const LEGACY_DEFAULT_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "bash",
    "discover_tools",
    "web_search",
    "ask_user_question",
];
/// Tool schemas that are always advertised without discovery.
pub use spore_protocol::settings::MINIMAL_TOOL_CHOICES as MINIMAL_PROFILE_TOOLS;
/// Reserve room for the reply and compaction headroom when deciding to compact.
pub const DEFAULT_COMPACT_RESERVE_TOKENS: usize = 16_384;
pub const DEFAULT_COMPACT_THRESHOLD_PERCENT: usize = 80;
/// The absolute compaction threshold. The protocol settings schema owns the
/// value so that a settings reset and a fresh configuration agree.
pub use spore_protocol::settings::DEFAULT_COMPACT_AFTER_TOKENS;
/// Default recent agent and tool context retained after a checkpoint.
pub const DEFAULT_KEEP_RECENT_TOKENS: usize = 20_000;
/// Default output ceiling for one historical summary.
pub const DEFAULT_COMPACT_SUMMARY_TOKENS: usize = 16_384;
pub const MAX_COMPACT_SUMMARY_TOKENS: usize = 32_768;
pub const DEFAULT_PRUNE_MAX_CHARS: usize = 4_096;
pub const MAX_COMPACT_RESERVE_TOKENS: usize = 1_000_000;
pub const MAX_COMPACT_AFTER_TOKENS: usize = 1_000_000;
pub const MIN_COMPACT_THRESHOLD_PERCENT: usize = 1;
pub const MAX_COMPACT_THRESHOLD_PERCENT: usize = 100;
pub const MIN_PRUNE_CHARS: usize = 256;
pub const MAX_PRUNE_CHARS: usize = 16_384;
/// Maximum environment entries accepted from trusted shell configuration.
pub const MAX_SHELL_ENVIRONMENT_ENTRIES: usize = 64;
/// Maximum path length for an explicit shell home.
pub const MAX_SHELL_HOME_LENGTH: usize = 4_096;
/// Credential and secret locations always protected by forced host inspection.
const HOST_INSPECTION_PROTECTED_PATHS: &[&str] = &[
    ".ssh/**",
    ".aws/**",
    ".azure/**",
    ".kube/**",
    ".gnupg/**",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".bash_history",
    ".zsh_history",
    ".python_history",
    ".docker/config.json",
    ".config/gh/**",
    ".config/gcloud/**",
    ".mozilla/**",
    ".config/google-chrome/**",
    ".config/chromium/**",
    ".config/BraveSoftware/**",
    ".local/share/keyrings/**",
    ".env",
    ".env.*",
    "**/.env",
    "**/.env.*",
    "**/credentials.toml",
];

/// Bounded model-free pruning of old successful tool-result text.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextPruneConfig {
    pub enabled: bool,
    /// Maximum retained Unicode characters from each old result body.
    pub max_chars: usize,
}
impl Default for ContextPruneConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_chars: DEFAULT_PRUNE_MAX_CHARS,
        }
    }
}

/// Named permission presets. They never select a sandbox backend.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Preserve the resolved mode, tools, approvals, and delegation.
    #[default]
    Default,
    /// ASK with read-only tools and no delegation or network.
    Minimal,
    /// ACT with mutation tools gated by one-call approvals.
    Review,
    /// Reproducible benchmark posture: ACT, read-only tools, no network.
    Benchmark,
    /// Unattended ACT with approvals off and delegation enabled.
    Yolo,
}

impl Profile {
    pub const INVALID: &'static str =
        "profile must be default, minimal, review, benchmark, or yolo";

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "default" => Ok(Self::Default),
            "minimal" => Ok(Self::Minimal),
            "review" => Ok(Self::Review),
            "benchmark" => Ok(Self::Benchmark),
            "yolo" => Ok(Self::Yolo),
            _ => Err(Self::INVALID.into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Minimal => "minimal",
            Self::Review => "review",
            Self::Benchmark => "benchmark",
            Self::Yolo => "yolo",
        }
    }

    pub fn mode(self) -> Option<Mode> {
        match self {
            Self::Default => None,
            Self::Minimal => Some(Mode::Ask),
            Self::Review => Some(Mode::Act),
            Self::Benchmark | Self::Yolo => Some(Mode::Act),
        }
    }

    pub fn tools(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Default | Self::Yolo => None,
            Self::Minimal | Self::Benchmark => Some(MINIMAL_TOOLS),
            Self::Review => Some(REVIEW_TOOLS),
        }
    }

    pub fn tool_approvals(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::Review => Some(true),
            Self::Minimal | Self::Benchmark | Self::Yolo => Some(false),
        }
    }

    pub fn delegation_enabled(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::Yolo => Some(true),
            Self::Minimal | Self::Review | Self::Benchmark => Some(false),
        }
    }

    pub fn web_network(self) -> Option<bool> {
        match self {
            Self::Default | Self::Yolo => None,
            Self::Minimal | Self::Review | Self::Benchmark => Some(false),
        }
    }

    /// Apply preset fields unless an explicit launch value selected them first.
    pub fn apply(self, config: &mut Config, overrides: &Overrides) {
        config.profile = Some(self);
        if overrides.mode.is_none()
            && let Some(mode) = self.mode()
        {
            config.mode = mode;
        }
        if overrides.tools.is_none()
            && let Some(tools) = self.tools()
        {
            config.tools = tools.iter().map(|tool| (*tool).into()).collect();
        }
        if overrides.tool_approvals.is_none()
            && let Some(approvals) = self.tool_approvals()
        {
            config.tool_approvals = approvals;
        }
        if overrides.delegation_enabled.is_none()
            && let Some(delegation) = self.delegation_enabled()
        {
            config.delegation_enabled = delegation;
        }
        if overrides.web_network.is_none()
            && let Some(network) = self.web_network()
        {
            config.web_network = network;
        }
    }
}

/// Launch values that must beat a profile, including values from a selected config file.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub mode: Option<Mode>,
    pub tools: Option<Vec<String>>,
    pub tool_approvals: Option<bool>,
    pub delegation_enabled: Option<bool>,
    pub web_network: Option<bool>,
    pub backend: Option<String>,
}

impl Overrides {
    pub fn apply(&self, config: &mut Config) {
        if let Some(mode) = self.mode {
            config.mode = mode;
        }
        if let Some(tools) = &self.tools {
            config.tools = tools.clone();
        }
        if let Some(approvals) = self.tool_approvals {
            config.tool_approvals = approvals;
        }
        if let Some(delegation) = self.delegation_enabled {
            config.delegation_enabled = delegation;
        }
        if let Some(network) = self.web_network {
            config.web_network = network;
        }
        if let Some(backend) = &self.backend {
            config.backend = backend.clone();
        }
    }

    fn from_json(value: &serde_json::Value) -> Self {
        let Some(object) = value.as_object() else {
            return Self::default();
        };
        let field = |name: &str| object.get(name);
        Self {
            mode: field("mode").and_then(|value| serde_json::from_value(value.clone()).ok()),
            tools: field("tools").and_then(|value| serde_json::from_value(value.clone()).ok()),
            tool_approvals: field("tool_approvals")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            delegation_enabled: field("delegation_enabled")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            web_network: field("web_network")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            backend: field("backend").and_then(|value| serde_json::from_value(value.clone()).ok()),
        }
    }
}

/// Deterministic guard overrides. Workspace and read-only roots stay on
/// `Config`; every other [`spore_policy::guard::GuardPolicy`] field is here.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionsConfig {
    pub outside_read: spore_policy::guard::GuardAction,
    pub outside_write: spore_policy::guard::GuardAction,
    pub outside_shell: spore_policy::guard::GuardAction,
    pub bash_default: spore_policy::guard::GuardAction,
    pub bash_allow: Vec<String>,
    pub bash_deny: Vec<String>,
    pub protected_read: spore_policy::guard::GuardAction,
    pub protected_write: spore_policy::guard::GuardAction,
    pub protected_paths: Vec<String>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        let policy = spore_policy::guard::GuardPolicy::default();
        Self {
            outside_read: policy.outside_read,
            outside_write: policy.outside_write,
            outside_shell: policy.outside_shell,
            bash_default: policy.bash_default,
            bash_allow: policy.bash_allow,
            bash_deny: policy.bash_deny,
            protected_read: policy.protected_read,
            protected_write: policy.protected_write,
            protected_paths: policy.protected_paths,
        }
    }
}

impl PermissionsConfig {
    fn apply_to(&self, policy: &mut spore_policy::guard::GuardPolicy) {
        policy.outside_read = self.outside_read;
        policy.outside_write = self.outside_write;
        policy.outside_shell = self.outside_shell;
        policy.bash_default = self.bash_default;
        policy.bash_allow = self.bash_allow.clone();
        policy.bash_deny = self.bash_deny.clone();
        policy.protected_read = self.protected_read;
        policy.protected_write = self.protected_write;
        policy.protected_paths = self.protected_paths.clone();
    }
}

/// Keep the fixed validation messages emitted by the role deserializers while
/// hiding all other parser details that could echo configuration contents.
fn deserialization_error(error: impl std::fmt::Display) -> String {
    let message = error.to_string();
    if [
        crate::roles::INVALID_ROLE_ROUTE,
        crate::roles::INVALID_ROLE_MODEL,
    ]
    .contains(&message.as_str())
    {
        message
    } else {
        INVALID_CONFIGURATION.to_string()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub api_proxy: spore_protocol::api_proxy::Config,
    pub workspace: PathBuf,
    pub backend: String,
    /// Agent components, independent of the execution/sandbox backend.
    pub agent_backend: spore_agent::native::Composition,
    pub container_image: Option<String>,
    /// Aggregate and per-operation limits that the selected backend must enforce.
    pub quota: spore_policy::quota::QuotaRequest,
    pub sandbox_scan_limit: usize,
    pub mode: Mode,
    /// Optional deterministic permission preset. It is resolved before the
    /// tool loop and never selects a sandbox backend.
    pub permission_mode: Option<PermissionMode>,
    /// Explicit launch override for the approval policy. It applies to this
    /// session, is never written to the state directory, and is not a settings
    /// key because the persisted policy has a single owner.
    #[serde(skip)]
    pub approval_policy: Option<spore_policy::approval_policy::Mode>,
    /// Guard limits used by strict and guarded permission modes.
    pub permissions: PermissionsConfig,
    /// Named preset resolved before launch. It never changes `backend`.
    pub profile: Option<Profile>,
    pub provider: Option<Kind>,
    /// Force all model calls to one route; None enables automatic defaults.
    pub pinned_model: Option<crate::roles::RoleRoute>,
    /// Explicit ordered defaults. None preserves legacy provider/model/fallback launches.
    pub default_models: Option<crate::default_models::DefaultModels>,
    /// Explicit launch flags select a session route without changing saved defaults.
    #[serde(skip)]
    pub default_model_override: bool,
    /// Legacy defaults captured before automatic selection changes the active route.
    #[serde(skip)]
    pub launch_default_models: Option<crate::default_models::DefaultModels>,
    /// Optional provider/model used when the primary route cannot serve a turn.
    #[serde(default)]
    pub fallback: Option<crate::roles::RoleRoute>,
    /// Append ADHD-friendly presentation rules to the system prompt.
    #[serde(default)]
    pub adhd: bool,
    pub provider_retries: usize,
    /// Rotate to another stored account only after a typed quota rejection.
    pub provider_rotation: bool,
    /// After a quota rejection moves the route to another account, start one
    /// follow-up turn asking the model to continue the interrupted task.
    #[serde(default = "default_true")]
    pub auto_continue_on_quota: bool,
    /// Retired setting. A saved file from an older build still carries it, so
    /// the loader accepts the key and never writes it again.
    #[serde(default, skip_serializing)]
    pub automatic_job_response: bool,
    /// Optional wall-clock budget for one job. A longer `timeout_ms` warns only.
    #[serde(default)]
    pub job_budget_ms: Option<u64>,
    pub reasoning_effort: Option<spore_models::ReasoningEffort>,
    /// Stream and journal provider-exposed reasoning text for display and
    /// inspection. It is never added to model context.
    #[serde(skip, default = "default_true")]
    pub reasoning_trace: bool,
    /// Compact when the estimated request plus reply exceeds the window minus this reserve.
    pub compact_reserve_tokens: usize,
    /// Compact after this share of the model context window is used.
    pub compact_threshold_percent: usize,
    /// Compact at this absolute estimated token count. Zero disables it.
    pub compact_after_tokens: usize,
    /// Recent agent and tool context retained after a checkpoint.
    pub compact_keep_recent_tokens: usize,
    /// Output ceiling for one historical summary.
    pub compact_summary_tokens: usize,
    /// Retired. A saved config still carries the key, so the field stays and
    /// nothing reads it. Automatic threshold compaction always runs as a
    /// background summary of older interactions.
    #[serde(default, skip_serializing)]
    pub compact_parallel_prepare: bool,
    /// Retired with `compact_parallel_prepare`. Kept so an old file still loads.
    #[serde(default, skip_serializing)]
    pub compact_background: bool,
    /// Default model-free pruning of old successful tool-result text.
    pub context_prune: ContextPruneConfig,
    /// Explicit compatibility override for the old pruning switch.
    pub stale_tool_chars: Option<usize>,
    pub instruction_files: Vec<PathBuf>,
    pub deferred_tools: Vec<String>,
    /// Keep optional built-in tool schemas hidden until discovery loads them.
    pub defer_optional_tools: bool,
    pub web_network: bool,
    /// Share the host network inside the Bubblewrap sandbox. Separate from
    /// `web_network`, which controls web tool access.
    pub sandbox_network: bool,
    /// Forward the launching user's SSH agent socket into Bubblewrap. Keys stay on the host.
    #[serde(default)]
    pub sandbox_ssh_agent: bool,
    /// Mount the host HOME read-only at its real path in the sandbox, and make
    /// `HOME` name that path, while the workspace and the writable roots stay
    /// the only writable project mounts.
    #[serde(default)]
    pub sandbox_read_only_home: bool,
    /// Maximum CPU cores for one shell command. Zero keeps every allowed core.
    #[serde(default)]
    pub sandbox_cpu_cores: u16,
    /// Maximum memory for one shell command, in mebibytes. Zero means no limit.
    #[serde(default)]
    pub sandbox_memory_mb: u64,
    /// Maximum disk space for the private scratch of one session, in mebibytes.
    /// Zero means no limit. The host measures the size during a command.
    #[serde(default = "default_sandbox_scratch_mb")]
    pub sandbox_scratch_mb: u64,
    /// Let the agent read the AWS shared credentials and config files.
    #[serde(default)]
    pub credentials_aws: bool,
    /// Let the agent read the Google Cloud application default credentials.
    #[serde(default)]
    pub credentials_gcloud: bool,
    /// Let the agent read the Kubernetes client configuration.
    #[serde(default)]
    pub credentials_kubernetes: bool,
    pub tool_approvals: bool,
    /// Session-only YOLO latch. It drops every path denial; the UI warns before it is set.
    #[serde(default)]
    pub yolo: bool,
    pub resources: Vec<crate::resources::Entry>,
    /// Per-skill availability. Frontmatter can only restrict these preferences.
    #[serde(default)]
    pub skills: BTreeMap<String, crate::resources::SkillPreference>,
    /// Optional host executable provisioning. This does not grant tool permissions.
    #[serde(default)]
    pub extensions: spore_protocol::extensions::Preferences,
    pub model: Option<String>,
    /// Explicit provider/model routes for named model roles.
    pub roles: BTreeMap<String, crate::roles::RoleRoute>,
    /// Prewalk mode. Runtime switching is applied by the turn router.
    pub prewalk: crate::roles::Prewalk,
    /// Role selected by prewalk. It must be configured when prewalk is not off.
    pub prewalk_into: crate::roles::Role,
    /// Optional passive advisor role. It never has tool authority.
    pub advisor: crate::roles::Advisor,
    pub endpoint: Option<String>,
    pub read_only_roots: Vec<PathBuf>,
    /// Extra project roots that stay writable inside the sandbox. The guard
    /// treats them like the workspace; each one gets its own bind mount.
    pub writable_roots: Vec<PathBuf>,
    pub state_dir: PathBuf,
    /// Age at which an idle session journal is deleted with everything it owns.
    /// 0 keeps every session.
    pub session_retention_days: u64,
    /// Stored text cap for one tool output in an archived page. Model context is
    /// never read from archived records, so only the page display is shortened.
    /// 0 keeps every archived output.
    pub archived_tool_limit_kb: u64,
    /// Trusted Git author and committer identity for agent shell commands.
    /// Explicit values override repository-local and global Git config.
    #[serde(default)]
    pub git: crate::git_identity::GitIdentity,
    /// Trusted, allowlisted environment overrides for shell commands. The
    /// provider process environment is never inherited. Set only through a
    /// trusted configuration file or explicit launch flags.
    #[serde(default)]
    pub shell_environment: BTreeMap<String, String>,
    /// Loaded from environment.env at startup. Never persisted in config.yml.
    #[serde(skip)]
    pub shared_environment: BTreeMap<String, String>,
    /// Under the `none` backend, shell commands start from the environment of
    /// the shell that launched Spore. Credentials and Spore variables are
    /// excluded, and `shell_environment` entries win. Default true. Launch
    /// only: `--clean-env` turns it off, and it is not a saved setting.
    #[serde(skip, default = "default_true")]
    pub inherit_environment: bool,
    /// Trusted absolute HOME/TMPDIR for shell commands under the `none`
    /// backend. This is an explicit host path, not a sandbox mount. None uses
    /// the state-owned default `<state_dir>/shell`.
    #[serde(default)]
    pub shell_home: Option<PathBuf>,
    pub tools: Vec<String>,
    /// Opt-in agents use the selected provider route and can incur additional usage.
    pub delegation_enabled: bool,
    /// Legacy YAML/JSON key `max_agents` is accepted on load; `max_subagents` is saved.
    #[serde(alias = "max_agents")]
    pub max_subagents: usize,
    pub modules: Vec<String>,
    /// Reviewed command hashes from the explicitly selected host configuration only.
    pub project_trust: Vec<crate::project_trust::Approval>,
    pub post_edit_diagnostics: BTreeMap<String, crate::diagnostics::Server>,
    pub background_checks: BTreeMap<String, crate::checks::Check>,
    /// Explicit offline fixture. Never selected automatically.
    pub script: Option<PathBuf>,
    /// Resume the newest message-bearing session in the current workspace when
    /// no explicit session or script was selected.
    pub auto_resume: bool,
    /// Forced host-inspection posture. Runtime-only; never loaded or persisted.
    #[serde(skip, default)]
    pub read_only_host: bool,
    /// Human-readable reason displayed in the forced host-inspection prompt.
    #[serde(skip, default)]
    pub read_only_reason: Option<String>,
}
fn default_sandbox_scratch_mb() -> u64 {
    spore_protocol::settings::DEFAULT_SANDBOX_SCRATCH_MB
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_proxy: spore_protocol::api_proxy::Config::default(),
            workspace: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            backend: "bubblewrap".into(),
            agent_backend: Default::default(),
            container_image: None,
            quota: spore_policy::quota::QuotaRequest::default(),
            sandbox_scan_limit: spore_policy::bubblewrap::DEFAULT_SCAN_LIMIT,
            mode: Mode::Act,
            permission_mode: None,
            approval_policy: None,
            permissions: PermissionsConfig::default(),
            profile: None,
            provider: None,
            pinned_model: None,
            default_models: None,
            default_model_override: false,
            launch_default_models: None,
            fallback: None,
            adhd: false,
            provider_retries: 2,
            provider_rotation: true,
            job_budget_ms: None,
            auto_continue_on_quota: true,
            automatic_job_response: false,
            reasoning_effort: None,
            reasoning_trace: true,
            compact_reserve_tokens: DEFAULT_COMPACT_RESERVE_TOKENS,
            compact_threshold_percent: DEFAULT_COMPACT_THRESHOLD_PERCENT,
            compact_after_tokens: DEFAULT_COMPACT_AFTER_TOKENS,
            compact_keep_recent_tokens: DEFAULT_KEEP_RECENT_TOKENS,
            compact_summary_tokens: DEFAULT_COMPACT_SUMMARY_TOKENS,
            compact_background: false,
            compact_parallel_prepare: false,
            context_prune: ContextPruneConfig::default(),
            stale_tool_chars: None,
            instruction_files: vec![],
            deferred_tools: vec![],
            defer_optional_tools: true,
            web_network: true,
            sandbox_network: true,
            sandbox_ssh_agent: false,
            sandbox_read_only_home: false,
            sandbox_cpu_cores: 0,
            sandbox_memory_mb: 0,
            sandbox_scratch_mb: spore_protocol::settings::DEFAULT_SANDBOX_SCRATCH_MB,
            credentials_aws: false,
            credentials_gcloud: false,
            credentials_kubernetes: false,
            tool_approvals: false,
            yolo: false,
            resources: vec![],
            skills: BTreeMap::new(),
            extensions: spore_protocol::extensions::Preferences::default(),
            model: None,
            roles: BTreeMap::new(),
            prewalk: crate::roles::Prewalk::Off,
            prewalk_into: crate::roles::Role::Smol,
            advisor: crate::roles::Advisor::default(),
            endpoint: None,
            read_only_roots: vec![],
            writable_roots: vec![],
            state_dir: crate::state::default_dir(),
            session_retention_days: spore_protocol::settings::DEFAULT_SESSION_RETENTION_DAYS,
            archived_tool_limit_kb: spore_protocol::settings::DEFAULT_ARCHIVED_TOOL_LIMIT_KB,
            shell_environment: BTreeMap::new(),
            shared_environment: BTreeMap::new(),
            git: crate::git_identity::GitIdentity::default(),
            inherit_environment: true,
            shell_home: None,
            tools: spore_protocol::settings::DEFAULT_TOOLS
                .iter()
                .map(|name| (*name).into())
                .collect(),
            delegation_enabled: false,
            max_subagents: 2,
            modules: vec![],
            project_trust: vec![],
            post_edit_diagnostics: BTreeMap::new(),
            background_checks: BTreeMap::new(),
            script: None,
            auto_resume: false,
            read_only_host: false,
            read_only_reason: None,
        }
    }
}
/// Files the AWS credential flag exposes. Narrow on purpose: a session token
/// under the same tree is not a long-lived key and stays denied.
const CREDENTIAL_AWS: &[&str] = &["~/.aws/credentials", "~/.aws/config"];
/// Files the Google Cloud credential flag exposes.
const CREDENTIAL_GCLOUD: &[&str] = &[
    "~/.config/gcloud/application_default_credentials.json",
    "~/.config/gcloud/credentials.db",
];
/// Files the Kubernetes credential flag exposes.
const CREDENTIAL_KUBERNETES: &[&str] = &["~/.kube/config"];

impl Config {
    /// Only explicitly selected host files are loaded. Repository discovery is absent.
    ///
    /// `.yml` and `.yaml` files are parsed as YAML; `.json` files are parsed as
    /// JSON. Unknown extensions try YAML first and then JSON. Parse and
    /// validation errors never include configuration contents.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("cannot read selected configuration: {e}"))?;
        if bytes.len() > 65536 {
            return Err("configuration exceeds 64 KiB".into());
        }
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        // Preserve YAML 1.2 scalar inference: `off` and `on` are role/model
        // strings, not YAML 1.1 booleans. Keep the parser's safety budgets.
        let mut yaml_options = serde_saphyr::Options::default();
        yaml_options.strict_booleans = true;
        match extension.as_deref() {
            Some("yml" | "yaml") => {
                let value: serde_json::Value =
                    serde_saphyr::from_slice_with_options(&bytes, yaml_options)
                        .map_err(|_| INVALID_CONFIGURATION.to_string())?;
                Self::from_json_value(value)
            }
            Some("json") => {
                let value: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|_| INVALID_CONFIGURATION.to_string())?;
                Self::from_json_value(value)
            }
            _ => match serde_saphyr::from_slice_with_options::<serde_json::Value>(
                &bytes,
                yaml_options,
            ) {
                Ok(value) => Self::from_json_value(value),
                Err(_) => {
                    let value: serde_json::Value = serde_json::from_slice(&bytes)
                        .map_err(|_| INVALID_CONFIGURATION.to_string())?;
                    Self::from_json_value(value)
                }
            },
        }
    }

    fn from_json_value(value: serde_json::Value) -> Result<Self, String> {
        let mut config: Self =
            serde_json::from_value(value.clone()).map_err(deserialization_error)?;
        if let Some(profile) = config.profile {
            profile.apply(&mut config, &Overrides::from_json(&value));
        } else {
            config.migrate_legacy_default_tools();
        }
        config.resolve_reasoning();
        config.validate()?;
        Ok(config)
    }

    /// Upgrade exact former factory lists only. Preserve custom tool restrictions.
    fn migrate_legacy_default_tools(&mut self) {
        let legacy: Vec<String> = LEGACY_DEFAULT_TOOLS
            .iter()
            .map(|name| (*name).into())
            .collect();
        let mut with_jobs = legacy.clone();
        with_jobs.insert(4, "jobs".into());
        let previous: Vec<String> = spore_protocol::settings::DEFAULT_TOOLS
            .iter()
            .filter(|&&name| name != "search")
            .map(|name| (*name).into())
            .collect();
        if self.tools == legacy || self.tools == with_jobs || self.tools == previous {
            if self.tools == legacy {
                self.tools.insert(4, "jobs".into());
            }
            self.tools.insert(1, "search".into());
        }
    }

    /// Atomically write this configuration as YAML with an owner-only file.
    ///
    /// The temporary file, persist, and parent-directory sync make a completed
    /// write durable. Error text never includes configuration contents.
    pub fn save_yaml(&self, path: &Path) -> io::Result<()> {
        use std::io::Write as _;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| io::Error::other("configuration needs a parent directory"))?;
        let bytes = serde_saphyr::to_string(self)
            .map_err(|_| io::Error::other("configuration serialization failed"))?;
        if bytes.len() > 65536 {
            return Err(io::Error::other("configuration exceeds 64 KiB"));
        }
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        temporary.write_all(bytes.as_bytes())?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        std::fs::File::open(parent)?.sync_all()
    }

    pub fn sessions_dir(&self) -> PathBuf {
        crate::state::sessions_dir(&self.state_dir)
    }

    /// The hard path denial lists for this configuration, and a notice when the
    /// saved file could not be used. A missing file gives the built-in defaults.
    /// An unsafe, invalid, or newer file also gives the defaults and never an
    /// empty list, so a damaged file cannot switch the denial off.
    pub fn deny_paths(&self) -> (spore_policy::deny_paths::DenyPaths, Option<String>) {
        if self.yolo {
            // YOLO accepts the documented risk: no path denies, not even the
            // built-in secret rows. The settings UI warns before it is set.
            return (
                spore_policy::deny_paths::DenyPaths {
                    deny_read: Vec::new(),
                    deny_write: Vec::new(),
                    allow_exceptions: Vec::new(),
                    writable_roots: Vec::new(),
                },
                None,
            );
        }
        let (mut paths, mut notice) = match spore_policy::deny_paths::load(&self.state_dir) {
            Ok(paths) => (paths, None),
            Err(error) => (
                spore_policy::deny_paths::DenyPaths::default(),
                Some(format!(
                    "Path permissions: using the built-in defaults. {error}."
                )),
            ),
        };
        // The built-in rows name `~/.spore`. The state directory can be elsewhere
        // (`SPORE_STATE_DIR` or a launch flag), so anchor the secret rows there too.
        let state = self.state_dir.to_string_lossy();
        let state = state.trim_end_matches('/');
        // Validate the complete effective lists before using any saved policy.
        // Falling back is explicit: never silently omit mandatory state rows.
        let state_rows = [
            spore_policy::deny_paths::STATE_DENY_READ,
            spore_policy::deny_paths::STATE_DENY_WRITE,
        ];
        let anchored = state_rows.map(|rows| {
            rows.iter()
                .map(|row| format!("{state}/{row}"))
                .collect::<Vec<_>>()
        });
        let mut complete = [paths.deny_read.clone(), paths.deny_write.clone()];
        for (list, rows) in complete.iter_mut().zip(&anchored) {
            let mut seen = std::collections::HashSet::new();
            list.retain(|row| seen.insert(row.clone()));
            for row in rows {
                if !list.contains(row) {
                    list.push(row.clone());
                }
            }
        }
        if complete
            .iter()
            .any(|list| list.len() > spore_policy::deny_paths::MAX_ROWS)
        {
            paths = spore_policy::deny_paths::DenyPaths::default();
            notice = Some(
                "Path permissions: using the built-in defaults. Saved denial lists leave no room for mandatory state protections. Remove redundant rows before retrying."
                    .into(),
            );
        } else {
            paths.deny_read = complete[0].clone();
            paths.deny_write = complete[1].clone();
        }
        // A credential flag adds narrow exception rows. The deny rows stay, so
        // only the named files become readable.
        for (enabled, rows) in [
            (self.credentials_aws, CREDENTIAL_AWS),
            (self.credentials_gcloud, CREDENTIAL_GCLOUD),
            (self.credentials_kubernetes, CREDENTIAL_KUBERNETES),
        ] {
            if !enabled {
                continue;
            }
            for row in rows {
                let row = (*row).to_owned();
                if !paths.allow_exceptions.contains(&row)
                    && paths.allow_exceptions.len() < spore_policy::deny_paths::MAX_ROWS
                {
                    paths.allow_exceptions.push(row);
                }
            }
        }
        for (list, rows) in [
            (
                &mut paths.deny_read,
                spore_policy::deny_paths::STATE_DENY_READ,
            ),
            (
                &mut paths.deny_write,
                spore_policy::deny_paths::STATE_DENY_WRITE,
            ),
        ] {
            for row in rows {
                let row = format!("{state}/{row}");
                if !list.contains(&row) && list.len() < spore_policy::deny_paths::MAX_ROWS {
                    list.push(row);
                }
            }
        }
        (paths, notice)
    }

    /// The folder that safe downloads write into. The workspace folder wins
    /// when it already exists, so a project can own its downloads.
    pub fn download_dir(&self) -> PathBuf {
        crate::downloads::resolve(&self.workspace, &self.state_dir)
    }

    /// Extra writable roots from the configuration file and from the user list
    /// in `path-permissions.json`, without duplicates.
    pub fn writable_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.writable_roots.clone();
        for row in &self.deny_paths().0.writable_roots {
            let path = PathBuf::from(row);
            if !roots.contains(&path) {
                roots.push(path);
            }
        }
        roots
    }

    /// Build the validated-input guard policy from this configuration.
    pub fn guard_policy(&self) -> spore_policy::guard::GuardPolicy {
        let mut policy = spore_policy::guard::GuardPolicy {
            workspace: self.workspace.clone(),
            read_only_roots: self.read_only_roots.clone(),
            writable_roots: self.writable_roots(),
            download_dir: Some(self.download_dir()),
            deny_paths: self.deny_paths().0,
            ..spore_policy::guard::GuardPolicy::default()
        };
        self.permissions.apply_to(&mut policy);
        // The permission and settings files live in the state directory. Keep
        // them readable when that directory is outside the workspace and home.
        // A hard denial still wins, and a write stays subject to the usual rules.
        if !policy
            .read_only_roots
            .iter()
            .any(|root| self.state_dir.starts_with(root))
        {
            policy.read_only_roots.push(self.state_dir.clone());
        }
        // The read-only home is a mount, so the agent must also be allowed to
        // read it. A denied path still wins, and a write there is refused.
        if self.sandbox_read_only_home
            && self.backend == "bubblewrap"
            && let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
            && !policy.read_only_roots.contains(&home)
        {
            policy.read_only_roots.push(home);
        }
        if self.backend == "none" && !self.read_only_host {
            policy.outside_read = spore_policy::guard::GuardAction::Allow;
            policy.protected_read = spore_policy::guard::GuardAction::Allow;
        }
        if self.read_only_host {
            let mut patterns = vec![
                self.state_dir.to_string_lossy().into_owned(),
                format!("{}/**", self.state_dir.display()),
            ];
            if let Ok(relative) = self.state_dir.strip_prefix(&self.workspace)
                && !relative.as_os_str().is_empty()
            {
                let relative = relative.to_string_lossy();
                patterns.push(relative.to_string());
                patterns.push(format!("{relative}/**"));
            }
            let mut seen = BTreeSet::new();
            policy
                .protected_paths
                .retain(|path| seen.insert(path.clone()));
            for pattern in patterns {
                if seen.insert(pattern.clone()) {
                    policy.protected_paths.push(pattern);
                }
            }
        }
        policy
    }

    pub fn read_only_host(&self) -> bool {
        self.read_only_host
    }

    pub fn read_only_reason(&self) -> Option<&str> {
        self.read_only_reason.as_deref()
    }

    /// Force a host-inspection session: read-only tools, no backend, no
    /// delegation, no network, and a deny-by-default guard that also blocks the
    /// state directory and common credential locations.
    pub fn force_read_only_host(&mut self, reason: impl Into<String>) {
        self.read_only_host = true;
        self.read_only_reason = Some(reason.into());
        self.backend = "none".into();
        self.container_image = None;
        self.delegation_enabled = false;
        self.max_subagents = 1;
        self.mode = Mode::Ask;
        self.permission_mode = Some(PermissionMode::Strict);
        self.tool_approvals = false;
        self.tools = vec!["read".into(), "inspect".into()];
        self.modules.clear();
        self.post_edit_diagnostics.clear();
        self.background_checks.clear();
        self.web_network = false;
        self.sandbox_network = false;
        self.sandbox_ssh_agent = false;
        self.auto_resume = false;
        self.defer_optional_tools = false;

        self.permissions.outside_read = spore_policy::guard::GuardAction::Allow;
        self.permissions.outside_write = spore_policy::guard::GuardAction::Deny;
        self.permissions.outside_shell = spore_policy::guard::GuardAction::Deny;
        self.permissions.bash_default = spore_policy::guard::GuardAction::Deny;
        self.permissions.bash_allow.clear();
        self.permissions.protected_read = spore_policy::guard::GuardAction::Deny;
        self.permissions.protected_write = spore_policy::guard::GuardAction::Deny;

        let mut protected = spore_policy::guard::GuardPolicy::default().protected_paths;
        protected.extend(
            HOST_INSPECTION_PROTECTED_PATHS
                .iter()
                .map(|pattern| (*pattern).to_owned()),
        );
        let mut seen = BTreeSet::new();
        protected.retain(|pattern| seen.insert(pattern.clone()));
        self.permissions.protected_paths = protected;
    }

    /// Resolve the launch permission preset onto the tool mode and approval
    /// switches. Guarded and permissive leave approvals as configured; strict
    /// and yolo turn them off. An absent preset changes nothing.
    pub fn apply_permission_mode(&mut self) {
        match self.permission_mode {
            Some(PermissionMode::Strict) => {
                self.mode = PermissionMode::Strict.mode();
                self.tool_approvals = false;
            }
            Some(PermissionMode::Guarded | PermissionMode::Permissive) => {
                self.mode = Mode::Act;
            }
            Some(PermissionMode::Yolo) => {
                self.mode = Mode::Act;
                self.tool_approvals = false;
            }
            None => {}
        }
    }

    /// The approval policy this launch selects. An explicit `--approval-policy`
    /// wins, then the deprecated `--permission-mode` preset. `None` keeps the
    /// persisted policy. The preset no longer changes ASK/ACT.
    pub fn launch_approval_policy(&self) -> Option<spore_policy::approval_policy::Mode> {
        self.approval_policy.or_else(|| {
            self.permission_mode.map(|mode| match mode {
                PermissionMode::Strict => spore_policy::approval_policy::Mode::Strict,
                PermissionMode::Guarded => spore_policy::approval_policy::Mode::Lax,
                PermissionMode::Permissive | PermissionMode::Yolo => {
                    spore_policy::approval_policy::Mode::Off
                }
            })
        })
    }

    pub fn project_command(
        &self,
        configuration: &Path,
        family: &str,
        name: &str,
    ) -> std::io::Result<crate::project_trust::ApprovedCommand> {
        crate::project_trust::command(
            &self.workspace,
            configuration,
            &self.project_trust,
            family,
            name,
        )
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.agent_backend.uses_pi() {
            self.agent_backend.runtime()?;
        }
        self.api_proxy.validate().map_err(str::to_string)?;
        crate::instructions::validate(&self.instruction_files)?;
        crate::resources::validate(&self.resources)?;
        crate::roles::validate_config(self)?;
        self.validate_shell()?;
        self.validate_routes()?;
        self.validate_limits()?;
        self.validate_sandbox_limits()?;
        self.validate_checks()?;
        self.validate_delegation()?;
        self.validate_backend()?;
        self.validate_tools()?;
        self.git.validate()?;
        self.validate_identity()
    }
    /// The sandbox core and memory bounds are checked before any command runs.
    fn validate_sandbox_limits(&self) -> Result<(), String> {
        spore_policy::scratch_limit::validate(self.sandbox_scratch_mb)
            .map_err(|error| format!("invalid sandbox limit: {error}"))?;
        spore_policy::limits::Limits::from_settings(self.sandbox_cpu_cores, self.sandbox_memory_mb)
            .validate()
            .map_err(|error| format!("invalid sandbox limit: {error}"))
    }
    fn validate_shell(&self) -> Result<(), String> {
        if self.shell_environment.len() > MAX_SHELL_ENVIRONMENT_ENTRIES {
            return Err(format!(
                "shell environment must have at most {MAX_SHELL_ENVIRONMENT_ENTRIES} entries"
            ));
        }
        if self.shell_environment.keys().any(String::is_empty) {
            return Err("shell environment keys must not be empty".into());
        }
        spore_policy::validate_shell_environment(&self.shell_environment)
            .map_err(|error| format!("invalid shell environment: {error}"))?;
        if let Some(home) = &self.shell_home {
            validate_shell_home(home)?;
        }
        Ok(())
    }
    fn validate_routes(&self) -> Result<(), String> {
        if self.permission_mode.is_some() {
            // Construction validates glob patterns, rule counts, and caps.
            spore_policy::guard::Guard::new(self.guard_policy())?;
        }
        if let Some(pinned) = &self.pinned_model {
            pinned.validate()?;
        }
        if let Some(fallback) = &self.fallback {
            fallback.validate()?;
        }
        if let Some(defaults) = &self.default_models {
            for (_, route) in defaults.routes() {
                route.validate(self)?;
            }
        }
        if (self.default_models.is_none() || self.default_model_override)
            && let Some(effort) = self.reasoning_effort
        {
            if self.script.is_some() {
                return Err("scripted providers do not support reasoning effort".into());
            }
            let kind = self.provider.unwrap_or(Kind::Codex);
            let mut provider = spore_models::http::HttpProvider::new(
                kind,
                self.model_id(),
                spore_models::auth::Secret::new(String::new()),
                self.endpoint.as_deref(),
                Some("capability-check".into()),
            )
            .map_err(|error| error.to_string())?;
            if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
                provider = provider.with_reasoning_plan(crate::model_discovery::reasoning_plan(
                    &kind,
                    &self.state_dir,
                    self.model_id(),
                ));
            } else if kind == Kind::OpenAiCompatible {
                provider = provider.with_reasoning_plan(
                    crate::model_discovery::compatible_reasoning_plan(
                        &self.state_dir,
                        self.endpoint.as_deref(),
                        self.model_id(),
                    ),
                );
            }
            provider
                .with_reasoning(Some(effort))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
    fn validate_limits(&self) -> Result<(), String> {
        if self.deferred_tools.len() > 32
            || self
                .deferred_tools
                .iter()
                .any(|name| name.is_empty() || name.len() > 128 || name == "discover_tools")
        {
            return Err("invalid deferred tool selection".into());
        }
        if self.compact_reserve_tokens > MAX_COMPACT_RESERVE_TOKENS {
            return Err("compaction reserve must be between 0 and 1000000 tokens".into());
        }
        if !(MIN_COMPACT_THRESHOLD_PERCENT..=MAX_COMPACT_THRESHOLD_PERCENT)
            .contains(&self.compact_threshold_percent)
        {
            return Err("compaction threshold percent must be between 1 and 100".into());
        }
        if self.compact_keep_recent_tokens > MAX_COMPACT_AFTER_TOKENS {
            return Err("recent context budget must be between 0 and 1000000 tokens".into());
        }
        if self.compact_summary_tokens > MAX_COMPACT_SUMMARY_TOKENS {
            return Err("summary output budget must be between 0 and 32768 tokens".into());
        }
        if self.compact_after_tokens > MAX_COMPACT_AFTER_TOKENS {
            return Err(
                "compaction absolute threshold must be between 0 and 1000000 tokens".into(),
            );
        }
        if !(MIN_PRUNE_CHARS..=MAX_PRUNE_CHARS).contains(&self.context_prune.max_chars) {
            return Err("context prune character limit must be between 256 and 16384".into());
        }
        if self
            .stale_tool_chars
            .is_some_and(|limit| !(MIN_PRUNE_CHARS..=MAX_PRUNE_CHARS).contains(&limit))
        {
            return Err("stale tool character limit must be between 256 and 16384".into());
        }
        if self.provider_retries > 2 {
            return Err("provider retries must be between 0 and 2".into());
        }
        Ok(())
    }
    fn validate_checks(&self) -> Result<(), String> {
        let has_all = |names: &[&str]| {
            names
                .iter()
                .all(|name| self.tools.iter().any(|tool| tool == name))
        };
        if self.background_checks.len() > 8
            || (!self.background_checks.is_empty() && !has_all(&["checks", "jobs", "bash"]))
            || (self.tools.iter().any(|tool| tool == "checks") && !has_all(&["jobs", "bash"]))
        {
            return Err("background checks require enabled checks, jobs, bash and at most eight configurations".into());
        }
        for (name, check) in &self.background_checks {
            if !valid_background_check(name, check) {
                return Err("invalid bounded background-check configuration".into());
            }
        }
        if self.post_edit_diagnostics.len() > 32
            || (!self.post_edit_diagnostics.is_empty()
                && !self.tools.iter().any(|name| name == "lsp"))
        {
            return Err(
                "post-edit diagnostics require enabled LSP and at most 32 extension mappings"
                    .into(),
            );
        }
        for (extension, server) in &self.post_edit_diagnostics {
            if !valid_diagnostic_mapping(extension, server) {
                return Err("invalid post-edit diagnostic mapping".into());
            }
        }
        Ok(())
    }
    fn validate_delegation(&self) -> Result<(), String> {
        if self.max_subagents == 0 || self.max_subagents > crate::delegation::MAX_AGENTS {
            return Err("max_subagents must be 1 through 8".into());
        }
        if !self.delegation_enabled && self.tools.iter().any(|name| name == "delegate") {
            return Err("the delegate tool requires delegation_enabled".into());
        }
        if self.project_trust.len() > 64 {
            return Err("too many project trust approvals".into());
        }
        let mut identities = BTreeSet::new();
        for approval in &self.project_trust {
            approval.validate()?;
            if !identities.insert((&approval.project_root, &approval.configuration)) {
                return Err("duplicate project trust approval".into());
            }
        }
        Ok(())
    }
    fn validate_backend(&self) -> Result<(), String> {
        if matches!(self.backend.as_str(), "docker" | "podman") {
            spore_policy::container::Runtime::new(
                &self.backend,
                self.container_image
                    .as_deref()
                    .ok_or("container backends require an explicit local container_image")?,
            )
            .map_err(|error| error.to_string())?;
        }
        if !["none", "bubblewrap", "docker", "podman"].contains(&self.backend.as_str()) {
            return Err("backend is unavailable; no fallback will be selected".into());
        }
        // `sandbox_read_only_home` is a Bubblewrap mount. Other backends ignore
        // it rather than refusing a backend switch that would force unrelated
        // edits first.
        self.quota.validate()?;
        let capabilities = if matches!(self.backend.as_str(), "docker" | "podman") {
            spore_policy::quota::QuotaCapabilities {
                aggregate_processes: true,
                memory: true,
                cpu: true,
                tmp: true,
            }
        } else {
            spore_policy::quota::QuotaCapabilities {
                aggregate_processes: true,
                ..Default::default()
            }
        };
        spore_policy::quota::QuotaReport::refuse(self.quota, &self.backend, capabilities)?;
        if !(1..=spore_policy::bubblewrap::MAX_SCAN_LIMIT).contains(&self.sandbox_scan_limit) {
            return Err("sandbox scan limit must be between 1 and 1000000".into());
        }
        Ok(())
    }
    /// Refuse a writable root that would expose the host or the credentials.
    /// A refused row is a configuration error, not a silent skip.
    fn validate_writable_roots(&self) -> Result<(), String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for root in &self.writable_roots {
            if !root.is_absolute() {
                return Err(format!(
                    "writable root must be absolute: {}",
                    root.display()
                ));
            }
            if root
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                return Err(format!(
                    "writable root cannot contain parent traversal: {}",
                    root.display()
                ));
            }
            // A dangerous path is refused by name, whether or not this host has it.
            // A sandbox can hide directories such as `/var`, and the answer must
            // not depend on that view.
            if DANGEROUS_WRITABLE_ROOTS
                .iter()
                .any(|refused| root == Path::new(refused))
            {
                return Err(format!("writable root is refused: {}", root.display()));
            }
            let resolved = match root.canonicalize() {
                Ok(resolved) => resolved,
                Err(_) => {
                    return Err(format!("writable root does not exist: {}", root.display()));
                }
            };
            if !resolved.is_dir() {
                return Err(format!(
                    "writable root must be a directory: {}",
                    root.display()
                ));
            }
            if DANGEROUS_WRITABLE_ROOTS
                .iter()
                .any(|refused| resolved == Path::new(refused))
            {
                return Err(format!("writable root is refused: {}", resolved.display()));
            }
            let credentials = [self.state_dir.clone(), crate::state::default_dir()];
            let relative_credentials = [
                PathBuf::from(".spore"),
                PathBuf::from(".ssh"),
                PathBuf::from(".aws"),
                PathBuf::from(".gnupg"),
            ];
            // The risk is a root that contains a credential directory, because
            // then the agent can write inside it. A project below the state
            // directory is not a credential exposure by itself.
            let is_credential = credentials
                .iter()
                .any(|base| base.starts_with(&resolved) || base == &resolved)
                || relative_credentials.iter().any(|relative| {
                    home.as_ref()
                        .is_some_and(|home| resolved == home.join(relative))
                });
            if is_credential
                || resolved == Path::new("/")
                || home.as_ref().is_some_and(|home| &resolved == home)
            {
                return Err(format!(
                    "writable root exposes credentials or the whole home: {}",
                    resolved.display()
                ));
            }
        }
        Ok(())
    }

    fn validate_identity(&self) -> Result<(), String> {
        if self
            .model
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        {
            return Err("invalid model identifier".into());
        }
        if self.modules.len() > 32
            || self.read_only_roots.len() > 32
            || self.writable_roots.len() > 32
        {
            return Err("too many modules, read-only roots, or writable roots".into());
        }
        self.validate_writable_roots()?;
        Ok(())
    }
    fn validate_tools(&self) -> Result<(), String> {
        let allowed = [
            "read",
            "inspect",
            "write",
            "edit",
            "bash",
            "search",
            "ast_search",
            "lsp",
            "debugger",
            "browser",
            "code_worker",
            "delegate",
            "jobs",
            "service",
            "checks",
            "ask_user_question",
            "todo",
            "runtime_contract",
            "discover_tools",
            "mcp",
            "web_search",
            "url_context",
            "resources",
        ];
        let mut seen = BTreeSet::new();
        for tool in &self.tools {
            let mcp_call = tool.strip_prefix("mcp__").is_some_and(|name| {
                name.len() <= 130
                    && name.split_once("__").is_some_and(|(server, tool)| {
                        !server.is_empty()
                            && server.len() <= 64
                            && tool.len() <= 64
                            && !server.contains("__")
                            && !tool.contains("__")
                            && !tool.is_empty()
                            && server
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                            && tool
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                    })
            });
            if (!allowed.contains(&tool.as_str()) && !mcp_call) || !seen.insert(tool) {
                return Err("unknown or duplicate built-in tool".into());
            }
        }
        if !self.tools.iter().any(|tool| tool == "bash") {
            if self.tools.iter().any(|tool| tool == "jobs") {
                return Err("managed jobs require enabled bash".into());
            }
            if self.tools.iter().any(|tool| tool == "service") {
                return Err("managed services require enabled bash".into());
            }
        }
        Ok(())
    }
    pub fn prepare_state(&mut self) -> std::io::Result<()> {
        use std::io;
        self.workspace = self.workspace.canonicalize()?;
        self.read_only_roots = self
            .read_only_roots
            .iter()
            .map(|p| p.canonicalize())
            .collect::<Result<_, _>>()?;
        // A writable root must already exist; a missing row is a launch error,
        // never a created directory.
        self.writable_roots = self
            .writable_roots
            .iter()
            .map(|p| p.canonicalize())
            .collect::<Result<_, _>>()?;
        let absolute = if self.state_dir.is_absolute() {
            self.state_dir.clone()
        } else {
            std::env::current_dir()?.join(&self.state_dir)
        };
        if absolute
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
        {
            return Err(io::Error::other(
                "state path cannot contain parent traversal",
            ));
        }
        let mut ancestor = absolute.as_path();
        let mut missing = vec![];
        while !ancestor.exists() {
            missing.push(
                ancestor
                    .file_name()
                    .ok_or_else(|| io::Error::other("invalid state path"))?
                    .to_os_string(),
            );
            ancestor = ancestor
                .parent()
                .ok_or_else(|| io::Error::other("invalid state parent"))?;
        }
        let mut resolved = ancestor.canonicalize()?;
        for name in missing.iter().rev() {
            resolved.push(name);
        }
        // Unsandboxed sessions accept host file access. Isolated sessions must
        // not mount their credentials. Host inspection protects them in its guard.
        if self.backend != "none"
            && !self.read_only_host
            && std::iter::once(&self.workspace)
                .chain(self.read_only_roots.iter())
                .chain(self.writable_roots.iter())
                .any(|root| resolved.starts_with(root))
        {
            return Err(io::Error::other(
                "state and credentials cannot be inside mounted project roots",
            ));
        }
        crate::state::ensure_layout(&resolved)?;
        self.state_dir = resolved;
        self.shared_environment = crate::shared_environment::load(&self.state_dir)?;
        // The download folder exists before any tool runs, with owner-only
        // rights, and old downloads leave at launch.
        let folder = crate::downloads::resolve(&self.workspace, &self.state_dir);
        if let Err(error) = crate::downloads::prepare(&folder) {
            return Err(io::Error::other(format!(
                "download folder {} was not created: {error}",
                folder.display()
            )));
        }
        let _ = crate::downloads::prune(&folder);
        if self.shell_home.is_some() || self.backend != "none" || !self.inherit_environment {
            let shell_home = self
                .shell_home
                .take()
                .unwrap_or_else(|| crate::state::shell_dir(&self.state_dir));
            prepare_shell_home(&shell_home)?;
            self.shell_home = Some(shell_home);
        }
        let path = crate::state::config_path(&self.state_dir);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.save_yaml(&path)?,
            Err(error) => return Err(error),
        }
        Ok(())
    }
    /// Explicitly deferred schemas plus, by default, every enabled tool that is
    /// not part of the minimal profile. `discover_tools` stays eager because it
    /// loads the deferred schemas, and MCP call names stay eager because they
    /// are policy entries rather than advertised schemas.
    pub fn effective_deferred_tools(&self) -> Vec<String> {
        if self.agent_backend.source("tools") == spore_agent::native::Source::Pi {
            return vec![];
        }
        let mut names = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push = |name: &str| {
            if MINIMAL_PROFILE_TOOLS.contains(&name)
                || name == "discover_tools"
                || name.starts_with("mcp__")
                || !seen.insert(name.to_string())
            {
                return;
            }
            names.push(name.to_string());
        };
        for name in &self.deferred_tools {
            push(name);
        }
        if self.defer_optional_tools {
            for name in &self.tools {
                push(name);
            }
            if self.delegation_enabled {
                push("delegate");
            }
        }
        names
    }

    pub fn effective_tools(&self) -> Vec<String> {
        if self.agent_backend.source("tools") == spore_agent::native::Source::Pi {
            return ["read", "bash", "edit", "write"]
                .into_iter()
                .filter(|name| self.tools.iter().any(|allowed| allowed == name))
                .map(str::to_owned)
                .collect();
        }
        let mut tools = self.tools.clone();
        if self.delegation_enabled && !tools.iter().any(|name| name == "delegate") {
            tools.push("delegate".into());
        }
        // Deferred schemas are unusable without the discovery tool, and a
        // policy that omits it denies every search/load call. Add it whenever
        // deferred tools exist; an explicit entry stays harmless and unique.
        if !self.effective_deferred_tools().is_empty()
            && !tools.iter().any(|name| name == "discover_tools")
        {
            tools.push("discover_tools".into());
        }
        tools
    }

    pub fn selected_provider(&self) -> Option<Kind> {
        self.provider
    }

    pub fn has_selection(&self) -> bool {
        self.provider.is_some()
    }

    /// Temporary compatibility shim while the rest of the tree migrates to an
    /// unselected provider. Always returns the Codex default when none is set.
    pub fn model_id(&self) -> &str {
        self.model.as_deref().unwrap_or(match self.provider {
            Some(Kind::OpenAi) => "gpt-4.1",
            Some(Kind::OpenAiCompatible) => "",
            Some(Kind::Anthropic) | Some(Kind::Claude) => "claude-sonnet-4-6",
            Some(Kind::OpenCode) | Some(Kind::OpenCodeGo) => "kimi-k3",
            Some(Kind::CommandCode) | Some(Kind::CommandCodeSub) => "gpt-6-sol",
            Some(Kind::Codex) | None => "gpt-6.1-sol",
        })
    }

    /// Replace stored reasoning preferences the active model cannot honor.
    pub fn resolve_reasoning(&mut self) {
        let state_dir = self.state_dir.clone();
        let endpoint = self.endpoint.clone();
        let provider = self.provider;
        let resolve = |kind, model: &str, effort| {
            crate::reasoning::resolve_reasoning_effort_for_endpoint(
                kind,
                &state_dir,
                model,
                effort,
                (provider == Some(kind))
                    .then_some(endpoint.as_deref())
                    .flatten(),
            )
        };
        if let Some(defaults) = self.default_models.as_mut() {
            for (_, route) in defaults.routes_mut() {
                route.thinking = resolve(route.provider, &route.model, route.thinking);
            }
        }
        if let Some(defaults) = self.launch_default_models.as_mut() {
            for (_, route) in defaults.routes_mut() {
                route.thinking = resolve(route.provider, &route.model, route.thinking);
            }
        }
        if let Some(route) = self.pinned_model.clone() {
            self.reasoning_effort = resolve(route.provider, &route.model, self.reasoning_effort);
        } else if let Some(kind) = self.provider {
            self.reasoning_effort = resolve(kind, self.model_id(), self.reasoning_effort);
        }
    }
}

fn valid_normal_path(path: &str) -> bool {
    Path::new(path)
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
}

fn valid_background_check(name: &str, check: &crate::checks::Check) -> bool {
    !name.is_empty()
        && name.len() <= 12
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !check.inputs.is_empty()
        && check.inputs.len() <= 32
        && (1..=110_000).contains(&check.timeout_ms)
        && !check.command.is_empty()
        && check.command.len() <= 128
        && !check.configuration.is_empty()
        && check.configuration.len() <= 1024
        && valid_normal_path(&check.configuration)
        && check
            .inputs
            .iter()
            .all(|input| !input.is_empty() && input.len() <= 1024 && valid_normal_path(input))
}

fn valid_diagnostic_mapping(extension: &str, server: &crate::diagnostics::Server) -> bool {
    !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && !server.server.is_empty()
        && server.server.len() <= 128
        && !server.language.is_empty()
        && server.language.len() <= 128
        && !server.configuration.is_empty()
        && server.configuration.len() <= 1024
        && valid_normal_path(&server.configuration)
}

fn validate_shell_home(home: &Path) -> Result<(), String> {
    let bytes = home.as_os_str().as_encoded_bytes();
    if !home.is_absolute() {
        return Err("shell home must be an absolute path".into());
    }
    if bytes.len() > MAX_SHELL_HOME_LENGTH {
        return Err(format!(
            "shell home must be at most {MAX_SHELL_HOME_LENGTH} bytes"
        ));
    }
    if bytes.contains(&0) {
        return Err("shell home must not contain NUL".into());
    }
    match std::fs::symlink_metadata(home) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("shell home must not be a symlink".into())
        }
        Ok(metadata) if !metadata.is_dir() => Err("shell home must be a directory".into()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect shell home: {error}")),
    }
}

/// Create a missing shell home owner-only, or validate an existing one. A final
/// symlink is never followed and an existing directory is never removed.
fn prepare_shell_home(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(io::Error::other("shell home must not be a symlink"));
            }
            if !metadata.is_dir() {
                return Err(io::Error::other("shell home must be a directory"));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(path)
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(path)
        }
        Err(error) => Err(error),
    }
}

fn default_true() -> bool {
    true
}
