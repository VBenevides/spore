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
        "anthropic" => Ok(Kind::Anthropic),
        "codex" => Ok(Kind::Codex),
        "claude" => Ok(Kind::Claude),
        "opencode" => Ok(Kind::OpenCode),
        "opencode-go" | "opencode_go" => Ok(Kind::OpenCodeGo),
        _ => Err(
            "provider must be openai, anthropic, codex, claude, opencode, or opencode-go".into(),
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
const DEFAULT_TOOLS: [&str; 8] = spore_protocol::settings::DEFAULT_TOOLS;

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

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("spore-server: {error}");
        std::process::exit(1);
    }
}
async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let startup = std::time::Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--execution-worker") {
        spore_policy::bubblewrap::worker_main().await?;
        return Ok(());
    }
    if args
        .iter()
        .any(|argument| argument == "-V" || argument == "--version")
    {
        println!("spore-server {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        eprint!("{}", help::TEXT);
        return Ok(());
    }
    let mut config = initial_config(&args)?;
    let mut overrides = Overrides::default();
    let mut shell_environment = BTreeMap::new();
    let mut profile = None;
    let mut index = 0;
    let mut command = None;
    let mut prompt_command = None;
    let mut recovery = None;
    let mut prompt_id = None;
    let mut tool_call = None;
    let mut decision = None;
    let mut evidence = None;
    let mut expected_records = None;
    let mut branch_page = None;
    let mut branch_name = None;
    let mut select = None;
    let mut remove = None;
    let mut method = None;
    let mut refresh = false;
    let mut read_only_requested = false;
    let mut read_only_reason: Option<String> = None;
    let mut resume = None;
    let mut tokens = None;
    let mut retries = None;
    let mut goal_command = None;
    let mut goal_operand = None;
    if args.first().is_some_and(|arg| arg.as_str() == "goal") {
        let mut position = 1;
        goal_command = Some(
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
            goal_operand = Some(operand.clone());
            position += 1;
        }
        index = position;
    }
    if args.first().is_some_and(|arg| arg.as_str() == "prompt") {
        let action = args
            .get(1)
            .map(String::as_str)
            .ok_or("prompt needs show, set FILE, or reset")?;
        match action {
            "show" | "reset" => {
                prompt_command = Some((action.to_string(), None));
                index = 2;
            }
            "set" => {
                let file = args
                    .get(2)
                    .filter(|arg| !arg.starts_with("--"))
                    .ok_or("prompt set needs a FILE")?;
                prompt_command = Some(("set".to_string(), Some(PathBuf::from(file.as_str()))));
                index = 3;
            }
            other => {
                return Err(format!(
                    "unknown prompt command {other}; use show, set FILE, or reset"
                )
                .into());
            }
        }
    }
    if args
        .first()
        .is_some_and(|arg| ["inspect", "reconcile", "branch"].contains(&arg.as_str()))
    {
        recovery = Some((
            args[0].clone(),
            args.get(1)
                .ok_or("recovery command needs a session identity")?
                .clone(),
        ));
        index = 2;
    }
    if args
        .first()
        .is_some_and(|arg| ["login", "logout", "key", "accounts", "models"].contains(&arg.as_str()))
    {
        command = Some((
            args[0].clone(),
            provider(
                args.get(1)
                    .ok_or("authentication command needs a provider")?,
            )?,
        ));
        index = 2;
    }
    while index < args.len() {
        let flag = &args[index];
        if flag == "--act" || flag == "--ask" {
            let mode = if flag == "--act" {
                Mode::Act
            } else {
                Mode::Ask
            };
            config.mode = mode;
            overrides.mode = Some(mode);
            index += 1;
            continue;
        }
        if flag == "--delegate" || flag == "--no-delegate" {
            let enabled = flag == "--delegate";
            config.delegation_enabled = enabled;
            overrides.delegation_enabled = Some(enabled);
            index += 1;
            continue;
        }
        if flag == "--clean-env" {
            config.inherit_environment = false;
            index += 1;
            continue;
        }
        if flag == "--read-only-host" {
            read_only_requested = true;
            read_only_reason = Some("started with --read-only-host".to_string());
            index += 1;
            continue;
        }
        if flag == "--refresh" {
            refresh = true;
            index += 1;
            continue;
        }
        if flag == "--auto-resume" || flag == "--no-auto-resume" {
            config.auto_resume = flag == "--auto-resume";
            index += 1;
            continue;
        }
        if flag == "--adhd" || flag == "--no-adhd" {
            config.adhd = flag == "--adhd";
            index += 1;
            continue;
        }
        if flag == "--reasoning-trace" || flag == "--no-reasoning-trace" {
            config.reasoning_trace = flag == "--reasoning-trace";
            index += 1;
            continue;
        }
        if flag == "--advisor" || flag == "--no-advisor" {
            config.advisor.enabled = flag == "--advisor";
            index += 1;
            continue;
        }
        let value = args.get(index + 1).ok_or("option requires a value")?;
        match flag.as_str() {
            "--config" => {}
            "--container-image" => config.container_image = Some(value.clone()),
            "--expected-records" => expected_records = Some(value.parse::<u64>()?),
            "--page" => {
                branch_page = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| "page must be a positive integer")?
                        .max(1),
                )
            }
            "--name" => branch_name = Some(value.clone()),
            "--prompt-id" => prompt_id = Some(value.parse::<u64>()?),
            "--tool-call" => tool_call = Some(value.clone()),
            "--decision" => {
                decision = Some(match value.as_str() {
                    "completed" => spore_harness::recovery::Decision::Completed,
                    "not-run" => spore_harness::recovery::Decision::NotRun,
                    _ => return Err("decision must be completed or not-run".into()),
                })
            }
            "--evidence" => evidence = Some(PathBuf::from(value)),
            "--select" => select = Some(value.clone()),
            "--remove" => remove = Some(value.clone()),
            "--method" => method = Some(value.clone()),
            "--tokens" => tokens = Some(value.parse::<u64>()?),
            "--retries" => retries = Some(value.parse::<u32>()?),
            "--workspace" => config.workspace = PathBuf::from(value),
            "--backend" => {
                config.backend = value.clone();
                overrides.backend = Some(value.clone());
            }
            "--profile" => profile = Some(Profile::parse(value)?),
            "--permission-mode" => config.permission_mode = Some(PermissionMode::parse(value)?),
            "--approval-policy" => {
                config.approval_policy = Some(
                    spore_policy::approval_policy::Mode::parse(value)
                        .ok_or("approval policy must be off, lax, or strict")?,
                )
            }
            "--tools-profile" => {
                config.tools = tools_profile(value)?;
                overrides.tools = Some(config.tools.clone());
            }
            "--max-agents" => config.max_agents = value.parse()?,
            "--sandbox-scan-limit" => {
                config.sandbox_scan_limit = value
                    .parse()
                    .map_err(|_| "sandbox scan limit must be a positive integer")?
            }
            "--provider" => config.provider = Some(provider(value)?),
            "--model" => config.model = Some(value.clone()),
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
            "--state-dir" => config.state_dir = PathBuf::from(value),
            "--shell-env" => shell_environment_entry(&mut shell_environment, value)?,
            "--shell-home" => config.shell_home = Some(parse_shell_home(value)?),
            "--read-only" => config.read_only_roots.push(value.into()),
            "--script" => config.script = Some(value.into()),
            "--resume" => resume = Some(value.clone()),
            _ => return Err(format!("unknown option {flag}").into()),
        }
        index += 2;
    }
    apply_shell_environment(&mut config, shell_environment)?;
    if let Some(selected) = profile {
        selected.apply(&mut config, &overrides);
    }
    // Forced host inspection wins over every explicit flag and profile, and it
    // must be in place before validation and state preparation.
    if let Some(reason) = &read_only_reason {
        config.force_read_only_host(reason.clone());
    }
    config.validate()?;
    if let Some((action, file)) = prompt_command {
        if recovery.is_some() || resume.is_some() {
            return Err("prompt commands cannot run a session or recovery operation".into());
        }
        if prompt_id.is_some()
            || tool_call.is_some()
            || decision.is_some()
            || evidence.is_some()
            || expected_records.is_some()
            || branch_page.is_some()
            || branch_name.is_some()
        {
            return Err("prompt commands do not accept reconciliation fields".into());
        }
        match action.as_str() {
            "show" => {
                config.prepare_state()?;
                let view = prompt::view(&config)?;
                print_prompt_text(&view.system)?;
            }
            "set" => {
                let path = file.ok_or("prompt set needs a FILE")?;
                let text = read_prompt_file(&path)?;
                config.prepare_state()?;
                prompt::set(&config, &text)?;
                println!(
                    "System prompt customization set at {}.",
                    prompt::customization_path(&config).display()
                );
            }
            "reset" => {
                config.prepare_state()?;
                if prompt::reset(&config)? {
                    println!("System prompt customization removed.");
                } else {
                    println!("No system prompt customization was present.");
                }
            }
            _ => unreachable!(),
        }
        return Ok(());
    }
    if let Some((action, session)) = recovery {
        if command.is_some() || resume.is_some() || config.script.is_some() {
            return Err("recovery commands cannot run a provider, prompt, or login".into());
        }
        if action == "branch" {
            if prompt_id.is_some()
                || tool_call.is_some()
                || decision.is_some()
                || evidence.is_some()
            {
                return Err("branch does not accept reconciliation fields".into());
            }
            let expected = expected_records.ok_or(
                "branch requires --expected-records to confirm the complete source boundary",
            )?;
            let output = match branch_page {
                Some(page) => {
                    let fork = spore_harness::branching::create_page(
                        &config.state_dir,
                        &session,
                        page,
                        expected,
                        branch_name.as_deref(),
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
                    if branch_name.is_some() {
                        return Err("--name requires --page".into());
                    }
                    let id =
                        spore_harness::branching::create(&config.state_dir, &session, expected)?;
                    serde_json::json!({"session":id,"source":session,"tools_replayed":false})
                }
            };
            println!("{}", output);
            return Ok(());
        }
        if expected_records.is_some() || branch_page.is_some() || branch_name.is_some() {
            return Err("--expected-records, --page, and --name require branch".into());
        }
        let mut journal = spore_harness::recovery::open(&config.state_dir, &session)?;
        if action == "inspect" {
            if prompt_id.is_some()
                || tool_call.is_some()
                || decision.is_some()
                || evidence.is_some()
            {
                return Err("inspect does not accept reconciliation fields".into());
            }
            use spore_agent::SessionStore;
            println!(
                "{}",
                serde_json::to_string_pretty(&spore_harness::recovery::inspect(
                    journal.records()
                )?)?
            );
        } else {
            let path = evidence.ok_or("reconcile requires --evidence with a reviewed text file")?;
            let text = spore_harness::recovery::read_evidence(&path)?;
            spore_harness::recovery::reconcile(
                &mut journal,
                prompt_id.ok_or("reconcile requires --prompt-id")?,
                &tool_call.ok_or("reconcile requires --tool-call")?,
                decision.ok_or("reconcile requires --decision")?,
                &text,
            )?;
            println!("Reconciliation saved. No tool was replayed.");
        }
        return Ok(());
    }
    if prompt_id.is_some()
        || tool_call.is_some()
        || decision.is_some()
        || evidence.is_some()
        || expected_records.is_some()
        || branch_page.is_some()
        || branch_name.is_some()
    {
        return Err("reconciliation fields require the reconcile command".into());
    }
    let preparation = std::time::Instant::now();
    if let Err(error) = config.prepare_state() {
        if let Some(reason) =
            read_only_fallback_reason(&error.to_string(), read_only_reason.is_some())
        {
            read_only_reason = Some(reason.to_string());
            config.force_read_only_host(reason.to_string());
            config.prepare_state()?;
        } else {
            return Err(error.into());
        }
    }
    let preparation_ms = preparation.elapsed().as_millis() as u64;
    if let Some(action) = goal_command {
        let goals = spore_harness::goals::Goals::new(config.state_dir.clone());
        let budget = spore_harness::goals::Budget {
            max_tokens: tokens.unwrap_or(spore_harness::goals::Budget::default().max_tokens),
            max_retries: retries.unwrap_or(spore_harness::goals::Budget::default().max_retries),
        };
        let goal = match action.as_str() {
            "status" => goals.load()?,
            "start" => Some(
                goals.start(
                    goal_operand
                        .as_deref()
                        .ok_or("goal start needs an objective")?,
                    budget,
                    None,
                )?,
            ),
            "complete" => Some(
                goals.complete(
                    goal_operand
                        .as_deref()
                        .map(|output| vec![output.to_string()])
                        .as_deref()
                        .ok_or("goal complete needs one durable output")?,
                )?,
            ),
            "pause" => Some(goals.pause()?),
            "resume" => Some(goals.resume()?),
            "stop" => Some(goals.stop(goal_operand.as_deref().unwrap_or("stopped by operator"))?),
            other => return Err(format!("unknown goal command {other}").into()),
        };
        match goal {
            Some(goal) => println!("{}", serde_json::to_string(&goal)?),
            None => println!("null"),
        }
        return Ok(());
    }
    let stop = CancellationToken::new();
    let signal = stop.clone();
    let handler = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    if (read_only_requested || read_only_reason.is_some())
        && let Some((action, _)) = &command
    {
        let writes = match action.as_str() {
            "logout" | "key" => true,
            "accounts" => select.is_some() || remove.is_some(),
            "models" => refresh,
            _ => true,
        };
        if writes {
            return Err(
                "read-only host inspection does not allow credential or model writes".into(),
            );
        }
    }
    if let Some((action, kind)) = command {
        let store = credential_store(&config.state_dir);
        let mut reader = BufReader::new(tokio::io::stdin().take(16385));
        match action.as_str() {
            "logout" => {
                if method.is_some() {
                    return Err("--method requires login opencode-go".into());
                }
                store.remove(kind.credential_id())?;
                eprintln!("Credentials removed for {}.", kind.credential_id());
            }
            "key" => {
                if method.is_some() {
                    return Err(
                        "unsupported login method; use `login opencode-go --method oauth` for OAuth"
                            .into(),
                    );
                }
                if kind.subscription() {
                    return Err("use login for subscription providers".into());
                }
                eprintln!("Read API key from stdin; do not put it in a command argument.");
                let mut line = String::new();
                tokio::select! {_=stop.cancelled()=>return Err("cancelled".into()),result=reader.read_line(&mut line)=>{result?;}}
                let key = spore_models::auth::resolve_key(Some(line.trim()), None, None)?;
                let account = store
                    .upsert_account(kind.credential_id(), Credential::api_key(key.expose()))?;
                eprintln!("API key saved as {}.", account.id);
            }
            "accounts" => {
                if method.is_some() {
                    return Err("--method requires login opencode-go".into());
                }
                if select.is_some() && remove.is_some() {
                    return Err("accounts accepts one of --select or --remove".into());
                }
                let id = kind.credential_id();
                match (select, remove) {
                    (Some(account), None) => {
                        store.select(id, Some(&account))?;
                        println!("Selected {account} for {id}.");
                    }
                    (None, Some(account)) => {
                        if !store.remove_account(id, &account)? {
                            return Err("account does not exist".into());
                        }
                        println!("Removed {account} from {id}. Secret material was deleted.");
                    }
                    (None, None) => {
                        println!("{}", serde_json::to_string(&store.summaries(id)?)?);
                    }
                    (Some(_), Some(_)) => unreachable!(),
                }
            }
            "models" => {
                if method.is_some() {
                    return Err("--method requires login opencode-go".into());
                }
                if select.is_some() || remove.is_some() {
                    return Err("models accepts only --refresh".into());
                }
                let environment = std::env::var(kind.api_key_variable()).ok();
                let token = spore_harness::model_discovery::credential(
                    kind,
                    &config.state_dir,
                    environment,
                )
                .ok();
                let report = spore_harness::model_discovery::list(
                    kind,
                    &config.state_dir,
                    token,
                    config.endpoint.as_deref(),
                    refresh,
                    stop.clone(),
                )
                .await?;
                println!("{}", serde_json::to_string(&report)?);
            }
            _ => {
                if select.is_some() || remove.is_some() || refresh {
                    return Err("--select, --remove, and --refresh require a command".into());
                }
                if kind == Kind::OpenCodeGo {
                    let method = method.as_deref().unwrap_or("oauth");
                    if method != "oauth" {
                        return Err(format!(
                            "unsupported login method {method} for opencode-go; use oauth or `key opencode-go` for an API key"
                        )
                        .into());
                    }
                    spore_server::opencode_go_login::login_opencode_go(
                        &config,
                        &mut std::io::stdout(),
                        stop.clone(),
                    )
                    .await?;
                    println!("OpenCode Go connected.");
                } else {
                    if method.is_some() {
                        return Err("--method is only supported for login opencode-go".into());
                    }
                    let flow = OAuthFlow::begin(kind)?;
                    eprintln!(
                        "Open this URL in your browser:\n{}\nPaste the full redirect URL or code#state here. Do not paste it into the agent conversation.",
                        flow.authorization_url()
                    );
                    let mut input = String::new();
                    tokio::select! {_=stop.cancelled()=>return Err("cancelled".into()),result=reader.read_line(&mut input)=>{result?;}}
                    let credentials = flow.exchange(&input, stop.clone()).await?;
                    let account = store.upsert_account(kind.credential_id(), credentials)?;
                    eprintln!("Subscription login saved as {}.", account.id);
                }
            }
        }
        handler.abort();
        return Ok(());
    }
    spore_harness::settings_store::apply_defaults(&mut config, &args)?;
    overrides.apply(&mut config);
    if let Some(selected) = profile {
        selected.apply(&mut config, &overrides);
    }
    // Settings and the second profile application must not widen a forced
    // host-inspection posture.
    if let Some(reason) = &read_only_reason {
        config.force_read_only_host(reason.clone());
    }
    config.validate()?;
    let worker = std::env::current_exe()?;
    let opening = std::time::Instant::now();
    let mut fallback_ms = None;
    let mut application =
        match Application::open(config.clone(), worker.clone(), resume.as_deref()).await {
            Ok(application) => application,
            Err(error) => {
                if let Some(reason) =
                    read_only_fallback_reason(&error.to_string(), read_only_reason.is_some())
                {
                    read_only_reason = Some(reason.to_string());
                    config.force_read_only_host(reason.to_string());
                    config.validate()?;
                    fallback_ms = Some(opening.elapsed().as_millis() as u64);
                    Application::open(config, worker, None).await?
                } else {
                    return Err(error.into());
                }
            }
        };
    let configuration_ms = (opening - startup).as_millis() as u64;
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
                .or(read_only_reason.as_deref())
                .unwrap_or("read-only mode is enforced")
        );
    }
    if !application.environment.isolation().filesystem {
        eprintln!("UNSANDBOXED: commands run with host-user permissions.");
    }
    let result =
        spore_server::serve(application, tokio::io::stdin(), tokio::io::stdout(), stop).await;
    handler.abort();
    if let Some(session) = result? {
        // Settings that are only read at launch need a fresh process. Keeping
        // the streams open lets the client keep its turn, queue and scrollback.
        return Err(restart_self(&session).into());
    }
    Ok(())
}

/// Replace this process image with the same program and arguments, resuming
/// `session` so the connected client never leaves the session it was reading.
#[cfg(unix)]
fn restart_self(session: &str) -> io::Error {
    use std::os::unix::process::CommandExt;
    let original: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut arguments: Vec<std::ffi::OsString> = Vec::with_capacity(original.len() + 2);
    let mut index = 0;
    while index < original.len() {
        if original[index] == "--resume" {
            index += 2;
            continue;
        }
        arguments.push(original[index].clone());
        index += 1;
    }
    arguments.push("--resume".into());
    arguments.push(session.into());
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
fn restart_self(_session: &str) -> io::Error {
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
    fn help_documents_read_only_host_only_when_main_parses_it() {
        // help.rs is another worker's file. Skip when it does not advertise the
        // flag yet; when it does, main.rs must actually parse that exact flag.
        if !help::TEXT.contains("--read-only-host") {
            return;
        }
        let parser = include_str!("main.rs");
        let needle = concat!("if flag == \"", "--read-only-host", "\"");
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
