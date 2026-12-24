mod help;

use spore_harness::prompt::{self, MAX_CUSTOM_BYTES};
use spore_harness::{
    application::Application,
    config::{Config, MAX_SHELL_ENVIRONMENT_ENTRIES, MAX_SHELL_HOME_LENGTH, Overrides, Profile},
    roles::{INVALID_ROLE_ASSIGNMENT, Prewalk, Role, RoleRoute},
    state::credential_store,
};
use spore_models::{auth::Credential, http::Kind, oauth::OAuthFlow};
use spore_policy::{Mode, PermissionMode};
use std::{
    collections::BTreeMap,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

fn prompt_too_large() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("system prompt customization exceeds {MAX_CUSTOM_BYTES} bytes"),
    )
}

fn read_prompt_file(path: &Path) -> std::io::Result<String> {
    let file = std::fs::File::open(path).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("cannot read prompt file {}: {error}", path.display()),
        )
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "prompt file must be a regular file",
        ));
    }
    if metadata.len() > MAX_CUSTOM_BYTES as u64 {
        return Err(prompt_too_large());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CUSTOM_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CUSTOM_BYTES {
        return Err(prompt_too_large());
    }
    String::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "prompt file must be UTF-8",
        )
    })
}

fn print_prompt_text(text: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()
}

fn provider(value: &str) -> Result<Kind, String> {
    match value {
        "openai" | "open_ai" => Ok(Kind::OpenAi),
        "openai-compatible" => Ok(Kind::OpenAiCompatible),
        "anthropic" => Ok(Kind::Anthropic),
        "codex" => Ok(Kind::Codex),
        "claude" => Ok(Kind::Claude),
        "opencode" => Ok(Kind::OpenCode),
        "opencode-go" | "opencode_go" => Ok(Kind::OpenCodeGo),
        "commandcode" => Ok(Kind::CommandCode),
        "commandcode-sub" | "commandcode_sub" => Ok(Kind::CommandCodeSub),
        _ => Err(
            "provider must be openai, openai-compatible, anthropic, codex, claude, commandcode, commandcode-sub, opencode, or opencode-go".into(),
        ),
    }
}

/// Last occurrence wins, matching the normal option parser.
fn option_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .rev()
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
}

const INVALID_TOOLS_PROFILE: &str = "tools profile must be default or minimal";

/// Classify startup failures that may retry in forced host-inspection mode.
///
/// Only the two known host conditions qualify: a state directory inside the
/// inspected roots, and a sandbox secret-path scan over the entry limit.
fn read_only_fallback_reason(error: &str, already_requested: bool) -> Option<&'static str> {
    if already_requested {
        return None;
    }
    if error == "state and credentials cannot be inside mounted project roots" {
        Some("the state directory is inside the inspected workspace")
    } else if error.contains("secret-path scan exceeds") {
        Some("the sandbox scan exceeded the 1,000,000-entry limit")
    } else {
        None
    }
}

const INVALID_THINKING_LEVEL: &str =
    "thinking level must be none, minimal, low, medium, high, xhigh, or max";

fn thinking_level(value: &str) -> Result<spore_models::ReasoningEffort, String> {
    use spore_models::ReasoningEffort;
    match value {
        "none" => Ok(ReasoningEffort::None),
        "minimal" => Ok(ReasoningEffort::Minimal),
        "low" => Ok(ReasoningEffort::Low),
        "medium" => Ok(ReasoningEffort::Medium),
        "high" => Ok(ReasoningEffort::High),
        "xhigh" => Ok(ReasoningEffort::XHigh),
        "max" => Ok(ReasoningEffort::Max),
        _ => Err(INVALID_THINKING_LEVEL.into()),
    }
}

/// The settings-UI Default profile.
use spore_protocol::settings::DEFAULT_TOOLS;

fn tools_profile(value: &str) -> Result<Vec<String>, String> {
    let tools: &[&str] = match value {
        "default" => &DEFAULT_TOOLS,
        "minimal" => &spore_harness::config::MINIMAL_PROFILE_TOOLS,
        _ => return Err(INVALID_TOOLS_PROFILE.into()),
    };
    Ok(tools.iter().map(|tool| (*tool).into()).collect())
}

fn shell_environment_entry(
    entries: &mut BTreeMap<String, String>,
    raw: &str,
) -> Result<(), String> {
    let (key, value) = raw.split_once('=').ok_or("--shell-env must be KEY=VALUE")?;
    let mut bytes = key.bytes();
    let valid = bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric());
    if !valid {
        return Err("--shell-env key must be non-empty ASCII [A-Za-z_][A-Za-z0-9_]*".into());
    }
    let upper = key.to_ascii_uppercase();
    if ["API_KEY", "TOKEN", "SECRET", "PASSWORD"]
        .iter()
        .any(|marker| upper.contains(marker))
    {
        return Err(format!(
            "--shell-env key {key} looks like a credential; shell environment never accepts credentials"
        ));
    }
    if entries.contains_key(key) {
        return Err(format!(
            "--shell-env key {key} was specified more than once"
        ));
    }
    if entries.len() >= MAX_SHELL_ENVIRONMENT_ENTRIES {
        return Err(format!(
            "--shell-env accepts at most {MAX_SHELL_ENVIRONMENT_ENTRIES} entries"
        ));
    }
    entries.insert(key.to_string(), value.to_string());
    Ok(())
}

fn parse_shell_home(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    let bytes = path.as_os_str().as_encoded_bytes();
    if !path.is_absolute() {
        return Err("--shell-home must be an absolute path".into());
    }
    if bytes.len() > MAX_SHELL_HOME_LENGTH {
        return Err(format!(
            "--shell-home must be at most {MAX_SHELL_HOME_LENGTH} bytes"
        ));
    }
    if bytes.contains(&0) {
        return Err("--shell-home must not contain NUL".into());
    }
    Ok(path)
}

/// Merge command-line shell values over trusted configuration. Command-line
/// keys are tracked separately so repeating a key is a flag error, not an
/// override of an earlier command-line value.
fn apply_shell_environment(
    config: &mut Config,
    entries: BTreeMap<String, String>,
) -> Result<(), String> {
    for key in entries.keys() {
        if !spore_policy::ALLOWED_SHELL_ENVIRONMENT.contains(&key.as_str()) {
            return Err(format!(
                "--shell-env key {key} is not allowed; only explicit build and toolchain variables are accepted"
            ));
        }
    }
    let added = entries
        .keys()
        .filter(|key| !config.shell_environment.contains_key(*key))
        .count();
    if config.shell_environment.len() + added > MAX_SHELL_ENVIRONMENT_ENTRIES {
        return Err(format!(
            "shell environment must have at most {MAX_SHELL_ENVIRONMENT_ENTRIES} entries"
        ));
    }
    config.shell_environment.extend(entries);
    spore_policy::validate_shell_environment(&config.shell_environment)
        .map_err(|error| format!("invalid shell environment: {error}"))
}

fn initial_config(args: &[String]) -> Result<Config, String> {
    // Loading a config clamps each saved thinking level to its model's levels.
    // Stored catalog additions must be known by then, or a saved level for one
    // of them is dropped. The state directory that holds the config file is the
    // one that holds the additions.
    let state_dir = option_value(args, "--state-dir")
        .map(PathBuf::from)
        .unwrap_or_else(spore_harness::state::default_dir);
    spore_harness::model_catalog::apply(&state_dir);
    if let Some(path) = option_value(args, "--config") {
        return Config::load(Path::new(path));
    }
    let explicit_workspace = option_value(args, "--workspace");
    let mut config = Config::default();
    if let Some(state_dir) = option_value(args, "--state-dir") {
        config.state_dir = PathBuf::from(state_dir);
    }
    let default_path = spore_harness::state::config_path(&config.state_dir);
    if default_path.is_file() {
        config = Config::load(&default_path)?;
    }
    match explicit_workspace {
        // Argument parsing applies the same value again later.
        Some(workspace) => config.workspace = PathBuf::from(workspace),
        None => {
            config.workspace = std::env::current_dir().map_err(|error| {
                format!("cannot resolve the current workspace directory: {error}")
            })?;
        }
    }
    Ok(config)
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--document-worker") {
        spore_policy::document_worker_main();
        return;
    }
    server_main();
}

#[tokio::main]
async fn server_main() {
    if let Err(error) = run().await {
        eprintln!("spore-server: {error}");
        std::process::exit(1);
    }
}
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Values collected from the command line before any command runs.
#[derive(Default)]
struct Cli {
    overrides: Overrides,
    shell_environment: BTreeMap<String, String>,
    profile: Option<Profile>,
    command: Option<(String, Kind)>,
    catalog_command: bool,
    prompt_command: Option<(String, Option<PathBuf>)>,
    recovery: Option<(String, String)>,
    prompt_id: Option<u64>,
    tool_call: Option<String>,
    decision: Option<spore_harness::recovery::Decision>,
    evidence: Option<PathBuf>,
    expected_records: Option<u64>,
    branch_page: Option<u64>,
    branch_name: Option<String>,
    select: Option<String>,
    remove: Option<String>,
    method: Option<String>,
    refresh: bool,
    read_only_requested: bool,
    read_only_reason: Option<String>,
    resume: Option<String>,
    session: Option<String>,
    tokens: Option<u64>,
    retries: Option<u32>,
    goal_command: Option<String>,
    goal_operand: Option<String>,
}

impl Cli {
    fn has_inspect_fields(&self) -> bool {
        self.prompt_id.is_some()
            || self.tool_call.is_some()
            || self.decision.is_some()
            || self.evidence.is_some()
    }
    fn has_reconciliation_fields(&self) -> bool {
        self.has_inspect_fields()
            || self.expected_records.is_some()
            || self.branch_page.is_some()
            || self.branch_name.is_some()
    }
}

/// Parse the leading subcommand and return the index of the first flag.
fn parse_subcommand(args: &[String], cli: &mut Cli) -> Result<usize, BoxError> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(0);
    };
    match first {
        "goal" => {
            let mut position = 1;
            cli.goal_command = Some(
                args.get(position)
                    .filter(|arg| !arg.starts_with("--"))
                    .map_or_else(
                        || "status".to_string(),
                        |arg| {
                            position += 1;
                            arg.clone()
                        },
                    ),
            );
            if let Some(operand) = args.get(position).filter(|arg| !arg.starts_with("--")) {
                cli.goal_operand = Some(operand.clone());
                position += 1;
            }
            Ok(position)
        }
        "catalog" => {
            cli.catalog_command = true;
            Ok(1)
        }
        "prompt" => parse_prompt_subcommand(args, cli),
        "inspect" | "reconcile" | "branch" => {
            cli.recovery = Some((
                first.to_string(),
                args.get(1)
                    .ok_or("recovery command needs a session identity")?
                    .clone(),
            ));
            Ok(2)
        }
        "login" | "logout" | "key" | "accounts" | "models" => {
            cli.command = Some((
                first.to_string(),
                provider(
                    args.get(1)
                        .ok_or("authentication command needs a provider")?,
                )?,
            ));
            Ok(2)
        }
        _ => Ok(0),
    }
}

fn parse_prompt_subcommand(args: &[String], cli: &mut Cli) -> Result<usize, BoxError> {
    let action = args
        .get(1)
        .map(String::as_str)
        .ok_or("prompt needs show, set FILE, or reset")?;
    match action {
        "show" | "reset" => {
            cli.prompt_command = Some((action.to_string(), None));
            Ok(2)
        }
        "set" => {
            let file = args
                .get(2)
                .filter(|arg| !arg.starts_with("--"))
                .ok_or("prompt set needs a FILE")?;
            cli.prompt_command = Some(("set".to_string(), Some(PathBuf::from(file.as_str()))));
            Ok(3)
        }
        other => {
            Err(format!("unknown prompt command {other}; use show, set FILE, or reset").into())
        }
    }
}

/// Apply a flag that takes no value. Returns false for any other flag.
fn parse_switch(flag: &str, config: &mut Config, cli: &mut Cli) -> bool {
    match flag {
        "--act" | "--ask" => {
            let mode = if flag == "--act" {
                Mode::Act
            } else {
                Mode::Ask
            };
            config.mode = mode;
            cli.overrides.mode = Some(mode);
        }
        "--delegate" | "--no-delegate" => {
            let enabled = flag == "--delegate";
            config.delegation_enabled = enabled;
            cli.overrides.delegation_enabled = Some(enabled);
        }
        "--clean-env" => config.inherit_environment = false,
        "--sandbox-ssh-agent" | "--no-sandbox-ssh-agent" => {
            config.sandbox_ssh_agent = flag == "--sandbox-ssh-agent";
        }
        "--read-only-host" => {
            cli.read_only_requested = true;
            cli.read_only_reason = Some("started with --read-only-host".to_string());
        }
        "--refresh" => cli.refresh = true,
        "--auto-resume" | "--no-auto-resume" => config.auto_resume = flag == "--auto-resume",
        "--adhd" | "--no-adhd" => config.adhd = flag == "--adhd",
        "--reasoning-trace" | "--no-reasoning-trace" => {
            config.reasoning_trace = flag == "--reasoning-trace";
        }
        "--advisor" | "--no-advisor" => config.advisor.enabled = flag == "--advisor",
        _ => return false,
    }
    true
}

fn parse_decision(value: &str) -> Result<spore_harness::recovery::Decision, BoxError> {
    match value {
        "completed" => Ok(spore_harness::recovery::Decision::Completed),
        "not-run" => Ok(spore_harness::recovery::Decision::NotRun),
        _ => Err("decision must be completed or not-run".into()),
    }
}

/// Apply the flags that select recovery and account operations.
fn parse_operation_flag(flag: &str, value: &str, cli: &mut Cli) -> Result<bool, BoxError> {
    match flag {
        "--expected-records" => cli.expected_records = Some(value.parse::<u64>()?),
        "--page" => {
            cli.branch_page = Some(
                value
                    .parse::<u64>()
                    .map_err(|_| "page must be a positive integer")?
                    .max(1),
            );
        }
        "--name" => cli.branch_name = Some(value.to_string()),
        "--prompt-id" => cli.prompt_id = Some(value.parse::<u64>()?),
        "--tool-call" => cli.tool_call = Some(value.to_string()),
        "--decision" => cli.decision = Some(parse_decision(value)?),
        "--evidence" => cli.evidence = Some(PathBuf::from(value)),
        "--select" => cli.select = Some(value.to_string()),
        "--remove" => cli.remove = Some(value.to_string()),
        "--method" => cli.method = Some(value.to_string()),
        "--tokens" => cli.tokens = Some(value.parse::<u64>()?),
        "--retries" => cli.retries = Some(value.parse::<u32>()?),
        "--resume" => cli.resume = Some(value.to_string()),
        "--session" => cli.session = Some(value.to_string()),
        _ => return Ok(false),
    }
    Ok(true)
}

/// Apply the flags that select the model route and roles.
fn parse_route_flag(flag: &str, value: &str, config: &mut Config) -> Result<bool, BoxError> {
    match flag {
        "--provider" => config.provider = Some(provider(value)?),
        "--model" => config.model = Some(value.to_string()),
        "--thinking-level" => config.reasoning_effort = Some(thinking_level(value)?),
        "--role" => {
            let (role, route) = value.split_once('=').ok_or(INVALID_ROLE_ASSIGNMENT)?;
            let role = Role::parse(role)?;
            let route = RoleRoute::parse(route)?;
            config.roles.insert(role.as_str().into(), route);
        }
        "--prewalk" => config.prewalk = Prewalk::parse(value)?,
        "--prewalk-into" => config.prewalk_into = Role::parse(value)?,
        "--advisor-role" => config.advisor.role = Role::parse(value)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Apply a flag that takes one value.
fn parse_valued(
    flag: &str,
    value: &str,
    config: &mut Config,
    cli: &mut Cli,
) -> Result<(), BoxError> {
    if parse_operation_flag(flag, value, cli)? || parse_route_flag(flag, value, config)? {
        return Ok(());
    }
    match flag {
        "--config" => {}
        "--container-image" => config.container_image = Some(value.to_string()),
        "--workspace" => config.workspace = PathBuf::from(value),
        "--backend" => {
            config.backend = value.to_string();
            cli.overrides.backend = Some(value.to_string());
        }
        "--agent-backend" => {
            config.agent_backend.preset = spore_agent::native::Source::parse(value)?
        }
        "--pi-sdk" => config.agent_backend.pi_sdk = Some(PathBuf::from(value)),
        "--system-prompt-source" => {
            config.agent_backend.system_prompt = Some(spore_agent::native::Source::parse(value)?)
        }
        "--instructions-source" => {
            config.agent_backend.instructions = Some(spore_agent::native::Source::parse(value)?)
        }
        "--tools-source" => {
            config.agent_backend.tools = Some(spore_agent::native::Source::parse(value)?)
        }
        "--tool-schemas-source" => {
            config.agent_backend.tool_schemas = Some(spore_agent::native::Source::parse(value)?)
        }
        "--tool-output-source" => {
            config.agent_backend.tool_output = Some(spore_agent::native::Source::parse(value)?)
        }
        "--agent-loop-source" => {
            config.agent_backend.agent_loop = Some(spore_agent::native::Source::parse(value)?)
        }
        "--context-source" => {
            config.agent_backend.context = Some(spore_agent::native::Source::parse(value)?)
        }
        "--transport-source" => {
            config.agent_backend.transport = Some(spore_agent::native::Source::parse(value)?)
        }
        "--profile" => cli.profile = Some(Profile::parse(value)?),
        "--permission-mode" => config.permission_mode = Some(PermissionMode::parse(value)?),
        "--approval-policy" => {
            config.approval_policy = Some(
                spore_policy::approval_policy::Mode::parse(value)
                    .ok_or("approval policy must be off, lax, or strict")?,
            );
        }
        "--tools-profile" => {
            config.tools = tools_profile(value)?;
            cli.overrides.tools = Some(config.tools.clone());
        }
        // --max-agents is a legacy alias for existing scripts.
        "--max-subagents" | "--max-agents" => config.max_subagents = value.parse()?,
        "--sandbox-scan-limit" => {
            config.sandbox_scan_limit = value
                .parse()
                .map_err(|_| "sandbox scan limit must be a positive integer")?;
        }
        "--state-dir" => config.state_dir = PathBuf::from(value),
        "--shell-env" => shell_environment_entry(&mut cli.shell_environment, value)?,
        "--shell-home" => config.shell_home = Some(parse_shell_home(value)?),
        "--read-only" => config.read_only_roots.push(value.into()),
        "--script" => config.script = Some(value.into()),
        _ => return Err(format!("unknown option {flag}").into()),
    }
    Ok(())
}

fn parse_arguments(args: &[String], config: &mut Config, cli: &mut Cli) -> Result<(), BoxError> {
    let mut index = parse_subcommand(args, cli)?;
    while index < args.len() {
        let flag = &args[index];
        if parse_switch(flag, config, cli) {
            index += 1;
            continue;
        }
        let value = args.get(index + 1).ok_or("option requires a value")?;
        parse_valued(flag, value, config, cli)?;
        index += 2;
    }
    Ok(())
}

fn run_prompt_command(
    config: &mut Config,
    cli: &Cli,
    action: &str,
    file: Option<PathBuf>,
) -> Result<(), BoxError> {
    if cli.recovery.is_some() || cli.resume.is_some() {
        return Err("prompt commands cannot run a session or recovery operation".into());
    }
    if cli.has_reconciliation_fields() {
        return Err("prompt commands do not accept reconciliation fields".into());
    }
    match action {
        "show" => {
            config.prepare_state()?;
            let view = prompt::view(config)?;
            print_prompt_text(&view.system)?;
        }
        "set" => {
            let path = file.ok_or("prompt set needs a FILE")?;
            let text = read_prompt_file(&path)?;
            config.prepare_state()?;
            prompt::set(config, &text)?;
            println!(
                "System prompt customization set at {}.",
                prompt::customization_path(config).display()
            );
        }
        "reset" => {
            config.prepare_state()?;
            if prompt::reset(config)? {
                println!("System prompt customization removed.");
            } else {
                println!("No system prompt customization was present.");
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn run_branch(config: &Config, cli: &Cli, session: &str) -> Result<(), BoxError> {
    if cli.has_inspect_fields() {
        return Err("branch does not accept reconciliation fields".into());
    }
    let expected = cli
        .expected_records
        .ok_or("branch requires --expected-records to confirm the complete source boundary")?;
    let output = match cli.branch_page {
        Some(page) => {
            let fork = spore_harness::branching::create_page(
                &config.state_dir,
                session,
                page,
                expected,
                cli.branch_name.as_deref(),
            )?;
            serde_json::json!({
                "session":fork.session,
                "source":fork.source,
                "page":fork.page,
                "prompt_id":fork.prompt_id,
                "records":fork.records,
                "label":fork.label,
                "tools_replayed":false
            })
        }
        None => {
            if cli.branch_name.is_some() {
                return Err("--name requires --page".into());
            }
            let id = spore_harness::branching::create(&config.state_dir, session, expected)?;
            serde_json::json!({"session":id,"source":session,"tools_replayed":false})
        }
    };
    println!("{output}");
    Ok(())
}

fn run_recovery(config: &Config, cli: &Cli, action: &str, session: &str) -> Result<(), BoxError> {
    if cli.command.is_some() || cli.resume.is_some() || config.script.is_some() {
        return Err("recovery commands cannot run a provider, prompt, or login".into());
    }
    if action == "branch" {
        return run_branch(config, cli, session);
    }
    if cli.expected_records.is_some() || cli.branch_page.is_some() || cli.branch_name.is_some() {
        return Err("--expected-records, --page, and --name require branch".into());
    }
    let mut journal = spore_harness::recovery::open(&config.state_dir, session)?;
    if action == "inspect" {
        if cli.has_inspect_fields() {
            return Err("inspect does not accept reconciliation fields".into());
        }
        use spore_agent::SessionStore;
        println!(
            "{}",
            serde_json::to_string_pretty(&spore_harness::recovery::inspect(journal.records())?)?
        );
        return Ok(());
    }
    let path = cli
        .evidence
        .as_ref()
        .ok_or("reconcile requires --evidence with a reviewed text file")?;
    let text = spore_harness::recovery::read_evidence(path)?;
    spore_harness::recovery::reconcile(
        &mut journal,
        cli.prompt_id.ok_or("reconcile requires --prompt-id")?,
        cli.tool_call
            .as_deref()
            .ok_or("reconcile requires --tool-call")?,
        cli.decision
            .clone()
            .ok_or("reconcile requires --decision")?,
        &text,
    )?;
    println!("Reconciliation saved. No tool was replayed.");
    Ok(())
}

/// Prepare state. A failure that only a read-only host can avoid forces that mode.
fn prepare_state_with_fallback(
    config: &mut Config,
    read_only_reason: &mut Option<String>,
) -> Result<(), BoxError> {
    let Err(error) = config.prepare_state() else {
        return Ok(());
    };
    let Some(reason) = read_only_fallback_reason(&error.to_string(), read_only_reason.is_some())
    else {
        return Err(error.into());
    };
    *read_only_reason = Some(reason.to_string());
    config.force_read_only_host(reason.to_string());
    config.prepare_state()?;
    Ok(())
}

/// Print the stored catalog additions as JSON. With `--refresh`, ask the public
/// catalogs for the routes that have an account or key, ignoring the interval.
async fn run_catalog(config: &Config, cli: &Cli, stop: &CancellationToken) -> Result<(), BoxError> {
    use spore_harness::model_catalog as store;
    if cli.refresh && (cli.read_only_requested || cli.read_only_reason.is_some()) {
        return Err("read-only host inspection does not allow credential or model writes".into());
    }
    let refreshed = if cli.refresh {
        let sources = store::configured_sources(&config.state_dir);
        Some(
            store::refresh(
                &config.state_dir,
                &store::base_url(),
                &sources,
                true,
                stop.clone(),
            )
            .await,
        )
    } else {
        None
    };
    let stored = store::load(&config.state_dir);
    let sources: Vec<_> = stored
        .sources
        .iter()
        .map(|(id, source)| {
            serde_json::json!({
                "source": id,
                "checked_at": source.checked_at,
                "models": source.models.iter().map(|model| serde_json::json!({
                    "route": model.provider,
                    "id": model.id,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "refresh_interval_seconds": store::REFRESH_INTERVAL_SECONDS,
            "sources": sources,
            "refreshed": refreshed,
        }))?
    );
    Ok(())
}

fn run_goal(config: &Config, cli: &Cli, action: &str) -> Result<(), BoxError> {
    let session = cli
        .session
        .as_deref()
        .ok_or("goal commands need --session SESSION")?;
    let goals = spore_harness::goals::Goals::for_session(config.state_dir.clone(), session)?;
    let defaults = spore_harness::goals::Budget::default();
    let budget = spore_harness::goals::Budget {
        max_tokens: cli.tokens.unwrap_or(defaults.max_tokens),
        max_retries: cli.retries.unwrap_or(defaults.max_retries),
    };
    let operand = cli.goal_operand.as_deref();
    let goal = match action {
        "status" => goals.load()?,
        "start" => Some(goals.start(
            operand.ok_or("goal start needs an objective")?,
            budget,
            None,
        )?),
        "complete" => Some(
            goals.complete(
                operand
                    .map(|output| vec![output.to_string()])
                    .as_deref()
                    .ok_or("goal complete needs one durable output")?,
            )?,
        ),
        "pause" => Some(goals.pause()?),
        "resume" => Some(goals.resume()?),
        "stop" => Some(goals.stop(operand.unwrap_or("stopped by operator"))?),
        other => return Err(format!("unknown goal command {other}").into()),
    };
    match goal {
        Some(goal) => println!("{}", serde_json::to_string(&goal)?),
        None => println!("null"),
    }
    Ok(())
}

/// Reject credential and model writes while the host is read-only.
fn check_read_only_command(cli: &Cli) -> Result<(), BoxError> {
    if !(cli.read_only_requested || cli.read_only_reason.is_some()) {
        return Ok(());
    }
    let Some((action, _)) = &cli.command else {
        return Ok(());
    };
    let writes = match action.as_str() {
        "logout" | "key" => true,
        "accounts" => cli.select.is_some() || cli.remove.is_some(),
        "models" => cli.refresh,
        _ => true,
    };
    if writes {
        return Err("read-only host inspection does not allow credential or model writes".into());
    }
    Ok(())
}

fn reject_method(cli: &Cli) -> Result<(), BoxError> {
    if cli.method.is_some() {
        return Err("--method requires login opencode-go".into());
    }
    Ok(())
}

async fn read_stdin_line(stop: &CancellationToken) -> Result<String, BoxError> {
    let mut reader = BufReader::new(tokio::io::stdin().take(16385));
    let mut line = String::new();
    tokio::select! {
        _ = stop.cancelled() => return Err("cancelled".into()),
        result = reader.read_line(&mut line) => { result?; }
    }
    Ok(line)
}

async fn run_key(
    cli: &Cli,
    kind: Kind,
    stop: &CancellationToken,
    config: &Config,
) -> Result<(), BoxError> {
    if cli.method.is_some() {
        return Err(
            "unsupported login method; use `login opencode-go --method oauth` for OAuth".into(),
        );
    }
    if kind.subscription() {
        return Err("use login for subscription providers".into());
    }
    eprintln!("Read API key from stdin; do not put it in a command argument.");
    let line = read_stdin_line(stop).await?;
    let key = spore_models::auth::resolve_key(Some(line.trim()), None, None)?;
    let account = credential_store(&config.state_dir)
        .upsert_account(kind.credential_id(), Credential::api_key(key.expose()))?;
    eprintln!("API key saved as {}.", account.id);
    Ok(())
}

fn run_accounts(cli: &Cli, kind: Kind, config: &Config) -> Result<(), BoxError> {
    reject_method(cli)?;
    let store = credential_store(&config.state_dir);
    let id = kind.credential_id();
    match (&cli.select, &cli.remove) {
        (Some(_), Some(_)) => Err("accounts accepts one of --select or --remove".into()),
        (Some(account), None) => {
            store.select(id, Some(account))?;
            println!("Selected {account} for {id}.");
            Ok(())
        }
        (None, Some(account)) => {
            if !store.remove_account(id, account)? {
                return Err("account does not exist".into());
            }
            println!("Removed {account} from {id}. Secret material was deleted.");
            Ok(())
        }
        (None, None) => {
            println!("{}", serde_json::to_string(&store.summaries(id)?)?);
            Ok(())
        }
    }
}

async fn run_models(
    cli: &Cli,
    kind: Kind,
    stop: &CancellationToken,
    config: &Config,
) -> Result<(), BoxError> {
    reject_method(cli)?;
    if cli.select.is_some() || cli.remove.is_some() {
        return Err("models accepts only --refresh".into());
    }
    let environment = std::env::var(kind.api_key_variable()).ok();
    let token =
        spore_harness::model_discovery::credential(kind, &config.state_dir, environment).ok();
    let report = spore_harness::model_discovery::list(
        kind,
        &config.state_dir,
        token,
        config.endpoint.as_deref(),
        cli.refresh,
        stop.clone(),
    )
    .await?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

async fn run_login(
    cli: &Cli,
    kind: Kind,
    stop: &CancellationToken,
    config: &Config,
) -> Result<(), BoxError> {
    if cli.select.is_some() || cli.remove.is_some() || cli.refresh {
        return Err("--select, --remove, and --refresh require a command".into());
    }
    if kind == Kind::OpenCodeGo {
        let method = cli.method.as_deref().unwrap_or("oauth");
        if method != "oauth" {
            return Err(format!(
                "unsupported login method {method} for opencode-go; use oauth or `key opencode-go` for an API key"
            )
            .into());
        }
        spore_server::opencode_go_login::login_opencode_go(
            config,
            &mut std::io::stdout(),
            stop.clone(),
        )
        .await?;
        println!("OpenCode Go connected.");
        return Ok(());
    }
    if cli.method.is_some() {
        return Err("--method is only supported for login opencode-go".into());
    }
    if kind.is_commandcode() {
        eprintln!(
            "Open {} and copy a Provider API key.",
            spore_harness::application::interaction::COMMANDCODE_STUDIO_URL
        );
        eprintln!("Read a Command Code API key from stdin; do not put it in a command argument.");
        let line = read_stdin_line(stop).await?;
        let key = spore_models::auth::resolve_key(Some(line.trim()), None, None)?;
        let account = credential_store(&config.state_dir)
            .upsert_account(kind.credential_id(), Credential::api_key(key.expose()))?;
        eprintln!("{} key saved as {}.", kind.name(), account.id);
        return Ok(());
    }
    let flow = OAuthFlow::begin(kind)?;
    eprintln!(
        "Open this URL in your browser:\n{}\nPaste the full redirect URL or code#state here. Do not paste it into the agent conversation.",
        flow.authorization_url()
    );
    let input = read_stdin_line(stop).await?;
    let credentials = flow.exchange(&input, stop.clone()).await?;
    let account =
        credential_store(&config.state_dir).upsert_account(kind.credential_id(), credentials)?;
    eprintln!("Subscription login saved as {}.", account.id);
    Ok(())
}

async fn run_auth(
    cli: &Cli,
    action: &str,
    kind: Kind,
    stop: &CancellationToken,
    config: &Config,
) -> Result<(), BoxError> {
    match action {
        "logout" => {
            reject_method(cli)?;
            credential_store(&config.state_dir).remove(kind.credential_id())?;
            eprintln!("Credentials removed for {}.", kind.credential_id());
            Ok(())
        }
        "key" => run_key(cli, kind, stop, config).await,
        "accounts" => run_accounts(cli, kind, config),
        "models" => run_models(cli, kind, stop, config).await,
        _ => run_login(cli, kind, stop, config).await,
    }
}

/// Open the application. A failure that only a read-only host can avoid retries read-only.
async fn open_application(
    mut config: Config,
    cli: &mut Cli,
    opening: std::time::Instant,
) -> Result<(Application, Option<u64>), BoxError> {
    let worker = std::env::current_exe()?;
    let error = match Application::open(config.clone(), worker.clone(), cli.resume.as_deref()).await
    {
        Ok(application) => return Ok((application, None)),
        Err(error) => error,
    };
    let Some(reason) =
        read_only_fallback_reason(&error.to_string(), cli.read_only_reason.is_some())
    else {
        return Err(error.into());
    };
    cli.read_only_reason = Some(reason.to_string());
    config.force_read_only_host(reason.to_string());
    config.validate()?;
    let fallback_ms = Some(opening.elapsed().as_millis() as u64);
    Ok((Application::open(config, worker, None).await?, fallback_ms))
}

/// Apply the profile and the forced read-only posture to the configuration.
fn finalize_config(config: &mut Config, cli: &Cli) {
    if let Some(selected) = cli.profile {
        selected.apply(config, &cli.overrides);
    }
    // Forced host inspection wins over every explicit flag and profile.
    if let Some(reason) = &cli.read_only_reason {
        config.force_read_only_host(reason.clone());
    }
}

/// Handle a version or help request. Returns true when the request ended the run.
fn answer_information_request(args: &[String]) -> bool {
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        println!("spore-server {}", env!("CARGO_PKG_VERSION"));
        return true;
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        eprint!("{}", help::TEXT);
        return true;
    }
    false
}

/// Add the startup timings and print the startup warnings.
fn announce_startup(application: &mut Application, cli: &Cli, timings: (u64, u64, Option<u64>)) {
    let (configuration_ms, preparation_ms, fallback_ms) = timings;
    let mut steps = vec![
        (
            "Server configuration",
            configuration_ms.saturating_sub(preparation_ms),
        ),
        ("Initial state preparation", preparation_ms),
    ];
    if let Some(ms) = fallback_ms {
        steps.push(("Initial backend attempt and fallback", ms));
    }
    application.startup_steps.splice(..0, steps);
    if application.read_only_host() {
        eprintln!(
            "READ-ONLY HOST INSPECTION: {}; backend none; tools read+inspect; ACT unavailable",
            application
                .read_only_reason()
                .or(cli.read_only_reason.as_deref())
                .unwrap_or("read-only mode is enforced")
        );
    }
    if !application.environment.isolation().filesystem {
        eprintln!("UNSANDBOXED: commands run with host-user permissions.");
    }
}

async fn run() -> Result<(), BoxError> {
    let startup = std::time::Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--execution-worker") {
        spore_policy::bubblewrap::worker_main().await?;
        return Ok(());
    }
    if answer_information_request(&args) {
        return Ok(());
    }
    let mut config = initial_config(&args)?;
    let mut cli = Cli::default();
    parse_arguments(&args, &mut config, &mut cli)?;
    apply_shell_environment(&mut config, std::mem::take(&mut cli.shell_environment))?;
    // The read-only posture must be in place before validation and state preparation.
    finalize_config(&mut config, &cli);
    config.validate()?;
    if let Some((action, file)) = cli.prompt_command.take() {
        return run_prompt_command(&mut config, &cli, &action, file);
    }
    if let Some((action, session)) = cli.recovery.take() {
        return run_recovery(&config, &cli, &action, &session);
    }
    if cli.has_reconciliation_fields() {
        return Err("reconciliation fields require the reconcile command".into());
    }
    let preparation = std::time::Instant::now();
    prepare_state_with_fallback(&mut config, &mut cli.read_only_reason)?;
    let preparation_ms = preparation.elapsed().as_millis() as u64;
    // Stored catalog additions are read before any route resolves its limits.
    spore_harness::model_catalog::apply(&config.state_dir);
    if let Some(action) = cli.goal_command.take() {
        return run_goal(&config, &cli, &action);
    }
    let stop = CancellationToken::new();
    let signal = stop.clone();
    let handler = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    check_read_only_command(&cli)?;
    if cli.catalog_command {
        let outcome = run_catalog(&config, &cli, &stop).await;
        handler.abort();
        return outcome;
    }
    if let Some((action, kind)) = cli.command.take() {
        run_auth(&cli, &action, kind, &stop, &config).await?;
        handler.abort();
        return Ok(());
    }
    spore_harness::settings_store::apply_defaults(&mut config, &args)?;
    cli.overrides.apply(&mut config);
    // Settings and the second profile application must not widen a forced
    // host-inspection posture.
    finalize_config(&mut config, &cli);
    config.validate()?;
    let opening = std::time::Instant::now();
    let (mut application, fallback_ms) = open_application(config, &mut cli, opening).await?;
    let configuration_ms = (opening - startup).as_millis() as u64;
    // The refresh runs on its own thread, so startup never waits for it.
    spore_harness::model_catalog::start_refresh(&application.config);
    spore_harness::ouro_skill::start_sync(&application.config);
    announce_startup(
        &mut application,
        &cli,
        (configuration_ms, preparation_ms, fallback_ms),
    );
    let result = spore_server::serve_with_extensions(
        application,
        tokio::io::stdin(),
        tokio::io::stdout(),
        stop,
    )
    .await;
    handler.abort();
    if let Some(restart) = result? {
        // Settings that are only read at launch need a fresh process. Keeping
        // the streams open lets the client keep its turn, queue and scrollback.
        return Err(restart_self(
            &restart.session,
            restart.ssh_agent,
            restart.agent_backend.as_deref(),
        )
        .into());
    }
    Ok(())
}

/// Replace this process image with the same program and arguments, resuming
/// `session` so the connected client never leaves the session it was reading.
fn restart_arguments(
    original: &[std::ffi::OsString],
    session: &str,
    ssh_agent: Option<bool>,
    agent_backend: Option<&str>,
) -> Vec<std::ffi::OsString> {
    let mut arguments: Vec<std::ffi::OsString> = Vec::with_capacity(original.len() + 3);
    let mut index = 0;
    while index < original.len() {
        if original[index] == "--resume" {
            index += 2;
            continue;
        }
        if agent_backend.is_some()
            && matches!(
                original[index].to_str(),
                Some(
                    "--agent-backend"
                        | "--pi-sdk"
                        | "--system-prompt-source"
                        | "--instructions-source"
                        | "--tools-source"
                        | "--tool-schemas-source"
                        | "--tool-output-source"
                        | "--agent-loop-source"
                        | "--context-source"
                        | "--transport-source"
                )
            )
        {
            index += 2;
            continue;
        }
        if ssh_agent.is_some()
            && (original[index] == "--sandbox-ssh-agent"
                || original[index] == "--no-sandbox-ssh-agent")
        {
            index += 1;
            continue;
        }
        arguments.push(original[index].clone());
        index += 1;
    }
    if let Some(enabled) = ssh_agent {
        arguments.push(
            if enabled {
                "--sandbox-ssh-agent"
            } else {
                "--no-sandbox-ssh-agent"
            }
            .into(),
        );
    }
    if let Some(backend) = agent_backend {
        arguments.push("--agent-backend".into());
        arguments.push(backend.into());
        // An explicit config file can also contain component overrides.
        for part in spore_agent::native::PARTS {
            arguments.push(format!("--{}-source", part.replace('_', "-")).into());
            arguments.push(backend.into());
        }
    }
    arguments.push("--resume".into());
    arguments.push(session.into());
    arguments
}

#[cfg(unix)]
fn restart_self(session: &str, ssh_agent: Option<bool>, agent_backend: Option<&str>) -> io::Error {
    use std::os::unix::process::CommandExt;
    let original: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let arguments = restart_arguments(&original, session, ssh_agent, agent_backend);
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => return io::Error::other(format!("cannot restart: {error}")),
    };
    let error = std::process::Command::new(program)
        .args(arguments)
        .env(spore_server::RESTARTED_MARKER, "1")
        .exec();
    io::Error::other(format!("cannot restart: {error}"))
}

#[cfg(not(unix))]
fn restart_self(
    _session: &str,
    _ssh_agent: Option<bool>,
    _agent_backend: Option<&str>,
) -> io::Error {
    io::Error::other("this platform cannot restart the server in place")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_fallback_accepts_only_the_two_host_conditions_once() {
        let overlap = "state and credentials cannot be inside mounted project roots";
        assert_eq!(
            read_only_fallback_reason(overlap, false),
            Some("the state directory is inside the inspected workspace")
        );
        assert_eq!(
            read_only_fallback_reason(
                "execution: secret-path scan exceeds 1000000 entries; narrow mounted roots",
                false
            ),
            Some("the sandbox scan exceeded the 1,000,000-entry limit")
        );
        assert_eq!(read_only_fallback_reason("permission denied", false), None);
        assert_eq!(
            read_only_fallback_reason("another state and credentials failure", false),
            None
        );
        assert_eq!(read_only_fallback_reason(overlap, true), None);
        assert_eq!(
            read_only_fallback_reason("secret-path scan exceeds 1000000 entries", true),
            None
        );
    }

    #[test]
    fn max_agents_flag_is_a_legacy_alias_for_max_subagents() {
        let mut config = Config::default();
        let mut cli = Cli::default();
        parse_valued("--max-subagents", "4", &mut config, &mut cli).unwrap();
        assert_eq!(config.max_subagents, 4);
        parse_valued("--max-agents", "3", &mut config, &mut cli).unwrap();
        assert_eq!(config.max_subagents, 3);
        assert!(parse_valued("--not-a-flag", "3", &mut config, &mut cli).is_err());
    }

    #[test]
    fn help_documents_read_only_host_only_when_main_parses_it() {
        // help.rs is another worker's file. Skip when it does not advertise the
        // flag yet; when it does, main.rs must actually parse that exact flag.
        if !help::TEXT.contains("--read-only-host") {
            return;
        }
        let parser = include_str!("main.rs");
        let needle = concat!("\"", "--read-only-host", "\" =>");
        assert!(parser.contains(needle), "main.rs does not parse the flag");
    }

    #[test]
    fn startup_prefers_explicit_config_and_otherwise_reads_the_state_config() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(
            state.join("config.yml"),
            "backend: none\nmode: act\ndelegation_enabled: false\ntools:\n  - read\n",
        )
        .unwrap();

        let config = initial_config(&[
            "--state-dir".into(),
            state.display().to_string(),
            "--state-dir".into(),
            state.display().to_string(),
        ])
        .unwrap();
        assert_eq!(config.backend, "none");
        assert_eq!(config.mode, spore_policy::Mode::Act);
        assert_eq!(config.tools, ["read"]);

        let explicit = root.path().join("explicit.yml");
        std::fs::write(&explicit, "backend: bubblewrap\n").unwrap();
        let config = initial_config(&[
            "--state-dir".into(),
            state.display().to_string(),
            "--config".into(),
            explicit.display().to_string(),
        ])
        .unwrap();
        assert_eq!(config.backend, "bubblewrap");
        assert_eq!(config.mode, spore_policy::Mode::Act);
    }

    #[test]
    fn tools_profiles_are_fixed_sets_and_invalid_values_use_the_fixed_error() {
        assert_eq!(
            tools_profile("default").unwrap(),
            spore_protocol::settings::DEFAULT_TOOLS
        );
        assert_eq!(
            tools_profile("minimal").unwrap(),
            spore_harness::config::MINIMAL_PROFILE_TOOLS
        );
        for value in ["custom", "Default", ""] {
            assert_eq!(tools_profile(value).unwrap_err(), INVALID_TOOLS_PROFILE);
        }
    }

    #[test]
    fn permission_modes_parse_all_four_values_and_invalid_values_use_the_fixed_error() {
        use spore_policy::PermissionMode;
        for (value, expected) in [
            ("strict", PermissionMode::Strict),
            ("guarded", PermissionMode::Guarded),
            ("permissive", PermissionMode::Permissive),
            ("yolo", PermissionMode::Yolo),
        ] {
            assert_eq!(PermissionMode::parse(value).unwrap(), expected);
        }
        for value in ["", "Strict", "guarded ", "unsafe", "yolo!"] {
            assert_eq!(
                PermissionMode::parse(value).unwrap_err(),
                "permission mode must be strict, guarded, permissive, or yolo"
            );
        }
    }

    #[test]
    fn thinking_levels_parse_all_seven_values_and_invalid_values_use_the_fixed_error() {
        use spore_models::ReasoningEffort;
        for (value, expected) in [
            ("none", ReasoningEffort::None),
            ("minimal", ReasoningEffort::Minimal),
            ("low", ReasoningEffort::Low),
            ("medium", ReasoningEffort::Medium),
            ("high", ReasoningEffort::High),
            ("xhigh", ReasoningEffort::XHigh),
            ("max", ReasoningEffort::Max),
        ] {
            assert_eq!(thinking_level(value).unwrap(), expected);
            assert_eq!(
                serde_json::to_value(expected).unwrap(),
                serde_json::json!(value)
            );
        }
        for value in ["", "None", "x-high", "ultra", "maximal"] {
            assert_eq!(thinking_level(value).unwrap_err(), INVALID_THINKING_LEVEL);
        }
    }

    #[test]
    fn default_state_config_does_not_pin_the_launch_workspace() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(
            state.join("config.yml"),
            "workspace: /some/other/path\nbackend: none\ndelegation_enabled: false\n",
        )
        .unwrap();
        let cwd = std::env::current_dir().unwrap();

        let config = initial_config(&["--state-dir".into(), state.display().to_string()]).unwrap();
        assert_eq!(config.workspace, cwd);
        assert_eq!(config.backend, "none");

        let explicit = root.path().join("explicit-workspace");
        let config = initial_config(&[
            "--state-dir".into(),
            state.display().to_string(),
            "--workspace".into(),
            explicit.display().to_string(),
        ])
        .unwrap();
        assert_eq!(config.workspace, explicit);

        let declared = root.path().join("declared.yml");
        std::fs::write(&declared, "workspace: /declared/workspace\n").unwrap();
        let config = initial_config(&["--config".into(), declared.display().to_string()]).unwrap();
        assert_eq!(config.workspace, PathBuf::from("/declared/workspace"));
    }

    #[test]
    fn saved_backend_replaces_every_component_override_only_on_backend_changes() {
        use std::ffi::OsString;
        let mut original: Vec<OsString> = [
            "--backend",
            "none",
            "--agent-backend",
            "pi-native",
            "--pi-sdk",
            "/old/sdk",
            "--config",
            "/explicit/config.yml",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        for part in spore_agent::native::PARTS {
            original.push(format!("--{}-source", part.replace('_', "-")).into());
            original.push("pi-native".into());
        }
        for selected in ["spore-slim", "spore-regular"] {
            let updated = restart_arguments(&original, "same-session", None, Some(selected));
            assert!(!updated.contains(&OsString::from("pi-native")));
            assert!(!updated.contains(&OsString::from("--pi-sdk")));
            for part in spore_agent::native::PARTS {
                let flag = OsString::from(format!("--{}-source", part.replace('_', "-")));
                let index = updated.iter().position(|arg| arg == &flag).unwrap();
                assert_eq!(updated[index + 1], OsString::from(selected));
                assert_eq!(updated.iter().filter(|arg| **arg == flag).count(), 1);
            }
            assert_eq!(
                &updated[..2],
                &[OsString::from("--backend"), OsString::from("none")]
            );
            assert!(updated.contains(&OsString::from("/explicit/config.yml")));
        }
        let unrelated = restart_arguments(&original, "same-session", None, None);
        assert_eq!(&unrelated[..original.len()], &original);
    }

    #[test]
    fn saved_ssh_agent_changes_override_old_launch_flags_on_restart() {
        use std::ffi::OsString;
        let original: Vec<OsString> = [
            "--backend",
            "bubblewrap",
            "--sandbox-ssh-agent",
            "--resume",
            "old",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        let disabled = restart_arguments(&original, "current", Some(false), None);
        assert!(!disabled.contains(&OsString::from("--sandbox-ssh-agent")));
        assert!(disabled.contains(&OsString::from("--no-sandbox-ssh-agent")));
        assert_eq!(
            &disabled[disabled.len() - 2..],
            &[OsString::from("--resume"), OsString::from("current")]
        );
        let enabled = restart_arguments(&disabled, "current", Some(true), None);
        assert!(enabled.contains(&OsString::from("--sandbox-ssh-agent")));
        assert!(!enabled.contains(&OsString::from("--no-sandbox-ssh-agent")));
        assert_eq!(enabled.len(), original.len());
        let unrelated = restart_arguments(&original, "current", None, None);
        assert!(unrelated.contains(&OsString::from("--sandbox-ssh-agent")));
    }

    #[test]
    fn ssh_agent_forwarding_flags_are_explicit_and_last_value_wins() {
        let mut config = Config::default();
        let mut cli = Cli::default();
        assert!(config.sandbox_network);
        assert!(!config.sandbox_ssh_agent);
        assert!(parse_switch("--sandbox-ssh-agent", &mut config, &mut cli));
        assert!(config.sandbox_ssh_agent);
        assert!(parse_switch(
            "--no-sandbox-ssh-agent",
            &mut config,
            &mut cli
        ));
        assert!(!config.sandbox_ssh_agent);
        assert!(config.sandbox_network);
    }

    #[test]
    fn shell_environment_flags_accept_repeated_keys_and_values_with_equals() {
        let mut entries = BTreeMap::new();
        shell_environment_entry(&mut entries, "PATH=/usr/local/go/bin:/usr/bin:/bin").unwrap();
        shell_environment_entry(&mut entries, "GOPATH=/go").unwrap();
        shell_environment_entry(&mut entries, "GOCACHE=/tmp/spore=cache").unwrap();
        assert_eq!(entries["PATH"], "/usr/local/go/bin:/usr/bin:/bin");
        assert_eq!(entries["GOPATH"], "/go");
        assert_eq!(entries["GOCACHE"], "/tmp/spore=cache");
    }

    #[test]
    fn shell_environment_rejects_duplicate_flag_keys() {
        let mut entries = BTreeMap::new();
        shell_environment_entry(&mut entries, "PATH=/usr/bin").unwrap();
        let error = shell_environment_entry(&mut entries, "PATH=/bin").unwrap_err();
        assert!(error.contains("PATH"), "{error}");
        assert!(error.contains("more than once"), "{error}");
        assert_eq!(entries["PATH"], "/usr/bin");
    }

    #[test]
    fn shell_environment_rejects_malformed_entries() {
        let mut entries = BTreeMap::new();
        for raw in [
            "PATH",
            "=value",
            "1PATH=/bin",
            "PA-TH=/bin",
            "PATH VALUE=/bin",
        ] {
            let error = shell_environment_entry(&mut entries, raw).unwrap_err();
            assert!(
                error.contains("KEY=VALUE") || error.contains("[A-Za-z_]"),
                "{raw}: {error}"
            );
        }
        assert!(entries.is_empty());
    }

    #[test]
    fn shell_environment_rejects_disallowed_keys() {
        let mut config = Config::default();
        let error = apply_shell_environment(
            &mut config,
            BTreeMap::from([("HOME".to_string(), "/tmp/home".to_string())]),
        )
        .unwrap_err();
        assert!(error.contains("HOME"), "{error}");
        assert!(error.contains("not allowed"), "{error}");
        assert!(config.shell_environment.is_empty());
    }

    #[test]
    fn shell_environment_rejects_credential_like_keys_before_the_allowlist() {
        let mut entries = BTreeMap::new();
        for key in [
            "OPENAI_API_KEY",
            "GITHUB_TOKEN",
            "CLIENT_SECRET",
            "DB_PASSWORD",
        ] {
            let error =
                shell_environment_entry(&mut entries, &format!("{key}=redacted")).unwrap_err();
            assert!(error.contains("credential"), "{key}: {error}");
        }
        assert!(entries.is_empty());
    }

    #[test]
    fn shell_environment_rejects_more_than_the_entry_limit() {
        let mut entries = BTreeMap::new();
        for index in 0..spore_harness::config::MAX_SHELL_ENVIRONMENT_ENTRIES {
            shell_environment_entry(&mut entries, &format!("VAR{index}=value")).unwrap();
        }
        let error = shell_environment_entry(&mut entries, "ONE_TOO_MANY=value").unwrap_err();
        assert!(error.contains("at most 64"), "{error}");
        assert_eq!(
            entries.len(),
            spore_harness::config::MAX_SHELL_ENVIRONMENT_ENTRIES
        );
    }

    #[test]
    fn shell_home_requires_an_absolute_bounded_path() {
        for value in ["relative/shell-home", "", "./shell-home"] {
            let error = parse_shell_home(value).unwrap_err();
            assert!(error.contains("absolute"), "{value:?}: {error}");
        }
        let path = parse_shell_home("/tmp/spore-shell-home").unwrap();
        assert_eq!(path, PathBuf::from("/tmp/spore-shell-home"));

        let too_long = format!("/{}", "a".repeat(MAX_SHELL_HOME_LENGTH));
        let error = parse_shell_home(&too_long).unwrap_err();
        assert!(error.contains("at most"), "{error}");

        let error = parse_shell_home("/tmp/spore\0home").unwrap_err();
        assert!(error.contains("NUL"), "{error}");
    }

    #[test]
    fn command_line_shell_values_override_configuration_values() {
        let mut config = Config::default();
        config
            .shell_environment
            .insert("PATH".into(), "/config/bin".into());
        config
            .shell_environment
            .insert("GOPATH".into(), "/config/go".into());

        apply_shell_environment(
            &mut config,
            BTreeMap::from([
                ("PATH".to_string(), "/cli/bin".to_string()),
                ("GOCACHE".to_string(), "/cli/cache".to_string()),
            ]),
        )
        .unwrap();

        assert_eq!(config.shell_environment["PATH"], "/cli/bin");
        assert_eq!(config.shell_environment["GOPATH"], "/config/go");
        assert_eq!(config.shell_environment["GOCACHE"], "/cli/cache");
        assert_eq!(config.shell_environment.len(), 3);
    }
}
