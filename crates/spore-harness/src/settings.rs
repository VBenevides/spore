//! Settings metadata and trusted update validation.
use crate::config::Config;
use crate::path_permissions::List as spore_harness_list;
use serde_json::Value;
use spore_protocol::settings::{self, Setting, Snapshot};

/// The stdio host is trusted; model/tool calls never enter this control path.
/// Passing validation permits persistence only, never live environment mutation.
/// A save is allowed while a turn runs: the store takes the values at once and
/// the host applies them before the next interaction.
pub fn authorize(
    update: &settings::Update,
    revision: u64,
    trusted: bool,
) -> Result<(), &'static str> {
    if !trusted {
        return Err("settings require the trusted client control channel");
    }
    if update.revision != revision {
        return Err("settings changed; reload before applying");
    }
    update.validate()
}

const EDITABLE_KEYS: &[&str] = &[
    "agent_backend",
    "provider",
    "pinned_model",
    "model",
    "backend",
    "mode",
    "permission_mode",
    "tools",
    "defer_optional_tools",
    "modules",
    "delegation_enabled",
    "max_subagents",
    "provider_rotation",
    "auto_continue_on_quota",
    "job_budget_ms",
    "fallback",
    "adhd",
    "compact_threshold_percent",
    "compact_after_tokens",
    "compact_keep_recent_tokens",
    "compact_summary_tokens",
    "sandbox_network",
    "sandbox_ssh_agent",
    "web_network",
    "sandbox_read_only_home",
    "sandbox_cpu_cores",
    "sandbox_memory_mb",
    "sandbox_scratch_mb",
    "credentials_aws",
    "credentials_gcloud",
    "credentials_kubernetes",
    "read_only_roots",
    "writable_roots",
    "session_retention_days",
    "archived_tool_limit_kb",
    "job_budget_ms",
    "git.name",
    "git.email",
    "quota",
];

/// The value a settings page shows for a key. Secrets and large lists show a summary.
fn display_value(config: &Config, values: &Value, key: &str) -> Value {
    let text = |value: String| Value::String(value);
    match key {
        "agent_backend" => {
            serde_json::to_value(config.agent_backend.preset).expect("serializable backend")
        }
        "pinned_model" => text(
            config
                .pinned_model
                .as_ref()
                .map(|route| route.label())
                .unwrap_or_else(|| "auto".into()),
        ),
        "fallback" => config
            .fallback
            .as_ref()
            .map(|route| {
                text(format!(
                    "{}/{}",
                    crate::roles::provider_name(route.provider),
                    route.model
                ))
            })
            .unwrap_or(Value::Null),
        "project_trust" => text(format!(
            "{} reviewed configuration(s)",
            config.project_trust.len()
        )),
        "post_edit_diagnostics" => text(format!(
            "{} file extension mapping(s)",
            config.post_edit_diagnostics.len()
        )),
        "background_checks" => text(format!(
            "{} configured check(s)",
            config.background_checks.len()
        )),
        "modules" => {
            let modules = crate::modules::Modules::shipped()
                .map(|modules| modules.names())
                .unwrap_or_default();
            text(format!(
                "{} available: {}",
                modules.len(),
                modules.join(", ")
            ))
        }
        "provider" => text(
            config
                .selected_provider()
                .map(crate::roles::provider_name)
                .unwrap_or_default()
                .into(),
        ),
        "model" => text(config.model.clone().unwrap_or_default()),
        "endpoint" => text(
            if config.endpoint.is_some() {
                "custom endpoint (redacted)"
            } else {
                "provider default"
            }
            .into(),
        ),
        "script" => text(
            if config.script.is_some() {
                "configured (redacted)"
            } else {
                "not configured"
            }
            .into(),
        ),
        _ => values[key].clone(),
    }
}

fn application_text(key: &str) -> &'static str {
    if key == "state_dir" {
        "new trusted launch"
    } else if settings::RESTART_KEYS.contains(&key) {
        "applied by an automatic restart"
    } else if settings::STORAGE_KEYS.contains(&key) {
        "next automatic cleanup or /storage clean"
    } else {
        "immediate after Apply"
    }
}

fn confirmation_text(key: &str) -> Option<String> {
    match key {
            "delegation_enabled" => Some("Delegation can incur extra provider usage. Child results require review. This setting changes on the restart that Apply performs.".into()),
            "backend" => Some("This changes the default backend for sessions without a stored choice. To change only the current session, cancel and use /sandbox. The none backend has no filesystem or network isolation; Bubblewrap isolates both. This setting changes on the restart that Apply performs.".into()),
            "sandbox_ssh_agent" => Some("Enabling the sandbox SSH agent lets sandbox commands authenticate and sign with loaded keys. Private keys are not exposed, but this access is not GitHub-scoped: commands can use any loaded key wherever it is accepted. Enable only for commands you trust. This setting changes on the restart that Apply performs.".into()),
            "sandbox_network" => Some("Sandbox network shares the host network inside Bubblewrap isolation. It changes on the restart that Apply performs and is separate from web tool network access.".into()),
            "web_network" => Some("Web network lets the web_search and url_context tools send queries and URLs to public servers. It changes on the restart that Apply performs and is separate from sandbox network access. Do not submit secrets.".into()),
            "sandbox_cpu_cores" => Some("A shell command may use at most this many cores. Zero keeps every core. The limit applies to each command and changes on the restart that Apply performs.".into()),
            "sandbox_scratch_mb" => Some("The private scratch of one session may use at most this much disk space. Zero removes the limit. The host measures the size every two seconds while a command runs, so a fast writer can pass the limit by a large margin before the next check. This is a guard against a runaway command and not a hard ceiling. A command over the limit ends with a named error. This setting changes on the restart that Apply performs.".into()),
            "sandbox_memory_mb" => Some("A shell command may use at most this much memory. Zero removes the limit. The kernel stops a command over the bound, and a host without a delegated cgroup refuses the command. This setting changes on the restart that Apply performs.".into()),
            "credentials_aws" => Some("The agent can read the AWS access key and secret, and any sandboxed command can read them too. The value becomes part of the session journal. This setting changes on the restart that Apply performs.".into()),
            "credentials_gcloud" => Some("The agent can read the Google Cloud application default credentials, and any sandboxed command can read them too. The refresh token becomes part of the session journal. This setting changes on the restart that Apply performs.".into()),
            "credentials_kubernetes" => Some("The agent can read the Kubernetes client configuration, and any sandboxed command can read it too. The cluster credentials become part of the session journal. This setting changes on the restart that Apply performs.".into()),
            "sandbox_read_only_home" => Some("Make home visible shows the real host HOME inside the sandbox as read-only at its real path, and HOME and `~` name that path. The workspace stays writable at its host path and at /workspace, Spore state stays readable, and the account store plus known credentials are masked. Not available with the none backend.".into()),
            "read_only_roots" => Some("Read-only paths expose host files to sandboxed tools on the restart that Apply performs. Mount only directories that are safe to read; the paths remain read-only.".into()),
            "writable_roots" => Some("Writable project roots stay writable inside Bubblewrap at their host paths, so one session can work across projects. .git/hooks, .git/config, and .spore inside a root stay read-only, and denied paths stay masked. The none backend ignores the mount and keeps the guard rules.".into()),
            "mode" => Some("Tool mode changes immediately after Apply. ACT permits configured write and execution tools; ASK restricts mutations. Existing policy checks remain active.".into()),
            "permission_mode" => Some("Permission mode changes the command approval posture on the restart that Apply performs. Strict is hard ASK, guarded applies deterministic guard decisions with one-call approvals, permissive keeps current ACT behavior, and yolo disables approvals. The sandbox backend does not change.".into()),
            "tools" => Some("Enabled tools change on the restart that Apply performs. Write, edit, and bash can change files or execute commands. The active sandbox and policy do not change now.".into()),
            "defer_optional_tools" => Some("Optional tool schemas stay hidden until discover_tools loads them. This setting changes on the restart that Apply performs; bare tools and discovery remain advertised.".into()),
            "modules" => Some("Modules add trusted compiled tools on the restart that Apply performs. A module's tools still need policy grants and can execute commands.".into()),
            _ => None,
    }
}

/// One action row per permission list. Each row names its list and shows how
/// many rows it holds, so a click opens the tab the user means.
fn push_path_permissions(config: &Config, entries: &mut Vec<Setting>) {
    let rows = crate::path_permissions::current(&config.state_dir);
    for (order, (list, name, count)) in [
        (
            spore_harness_list::DenyRead,
            "Blocked paths",
            rows.deny_read.len(),
        ),
        (
            spore_harness_list::DenyWrite,
            "Read-only paths",
            rows.deny_write.len(),
        ),
        (
            spore_harness_list::AllowExceptions,
            "Allowed exceptions",
            rows.allow_exceptions.len(),
        ),
        (
            spore_harness_list::WritableRoots,
            "Extra writable roots",
            rows.writable_roots.len(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        entries.push(Setting {
            key: format!("permissions.{}", list.name()),
            group: spore_protocol::settings::GROUP_SANDBOX.into(),
            value: Value::String(format!("{count} row(s)")),
            saved: None,
            source: "default".into(),
            scope: "user default".into(),
            application: "applied by an automatic restart".into(),
            restriction: None,
            choices: vec![],
            confirmation: None,
            kind: "action".into(),
            description: format!(
                "Open the {name} list. A add, E edit, D delete, R reset every list, Esc back."
            ),
            default: Value::Null,
            max_length: 0,
            order: 905 + order as u32,
        });
    }
}

fn config_entry(config: &Config, values: &Value, key: &str) -> Setting {
    let editable = EDITABLE_KEYS.contains(&key);
    let value = display_value(config, values, key);
    // Sandbox defaults that only the Bubblewrap backend consumes stay
    // greyed out instead of blocking a backend switch with edits.
    let inapplicable = (matches!(
        key,
        "sandbox_network" | "sandbox_ssh_agent" | "sandbox_read_only_home" | "sandbox_scratch_mb"
    ) && config.backend != "bubblewrap")
    .then(|| {
        format!(
            "Not used by the {} backend; sandbox network, the SSH agent, the visible home, and the scratch limit apply only to Bubblewrap",
            config.backend
        )
    });
    Setting {
        key: key.into(),
        group: settings::group(key).into(),
        value,
        saved: None,
        source: "active configuration".into(),
        scope: "user default".into(),
        application: application_text(key).into(),
        restriction: inapplicable
            .or_else(|| (!editable).then(|| "Set through explicit launch configuration".into())),
        choices: if key == "modules" {
            crate::modules::Modules::shipped()
                .map(|modules| modules.names().into_iter().map(Value::String).collect())
                .unwrap_or_default()
        } else {
            settings::choices(key)
        },
        kind: settings::kind(key).into(),
        description: settings::description(key).into(),
        default: settings::default_value(key),
        max_length: settings::max_length(key),
        order: settings::order(key),
        confirmation: confirmation_text(key),
    }
}

fn push_default_models(config: &Config, entries: &mut Vec<Setting>) {
    let defaults =
        serde_json::to_value(config.effective_default_models()).expect("serializable defaults");
    for (index, key) in settings::DEFAULT_MODEL_KEYS.into_iter().enumerate() {
        let slot = key.strip_prefix("default_models.").expect("slot key");
        entries.push(Setting {
            key: key.into(),
            group: settings::GROUP_AUTH.into(),
            value: defaults[slot].clone(),
            saved: None,
            source: "active configuration".into(),
            scope: "user default".into(),
            application: "new trusted launch".into(),
            restriction: None,
            choices: vec![],
            kind: settings::kind(key).into(),
            description: settings::description(key).into(),
            default: Value::Null,
            max_length: 256,
            order: index as u32 + 1,
            confirmation: None,
        });
    }
}

fn proxy_reasoning_choices(config: &Config) -> Vec<Value> {
    let route = if let Some(route) = &config.pinned_model {
        Some((route.provider, route.model.clone()))
    } else if config.api_proxy.provider_model != "current" {
        crate::roles::RoleRoute::parse(&config.api_proxy.provider_model)
            .ok()
            .map(|route| (route.provider, route.model))
    } else {
        config
            .provider
            .map(|kind| (kind, config.model_id().to_string()))
    };
    let mut choices = vec![Value::String("default".into())];
    if let Some((kind, model)) = route {
        choices.extend(
            crate::reasoning::cached_reasoning_levels_for_endpoint(
                kind,
                &config.state_dir,
                &model,
                (config.provider == Some(kind))
                    .then_some(config.endpoint.as_deref())
                    .flatten(),
            )
            .into_iter()
            .map(|level| Value::String(level.as_str().into())),
        );
    }
    choices
}

fn push_proxy(config: &Config, entries: &mut Vec<Setting>) {
    let proxy = serde_json::to_value(&config.api_proxy).expect("serializable proxy configuration");
    for (index, key) in spore_protocol::api_proxy::KEYS.into_iter().enumerate() {
        let field = key.strip_prefix("api_proxy.").expect("proxy key");
        entries.push(Setting {
            key: key.into(),
            group: settings::GROUP_API_PROXY.into(),
            value: proxy[field].clone(),
            saved: None,
            source: "active configuration".into(),
            scope: "user default".into(),
            application: "next proxy enable".into(),
            restriction: None,
            choices: if key == "api_proxy.reasoning_level" {
                proxy_reasoning_choices(config)
            } else {
                settings::choices(key)
            },
            confirmation: None,
            kind: settings::kind(key).into(),
            description: "Configure the local API proxy. Disable the proxy before edits.".into(),
            default: settings::default_value(key),
            max_length: settings::max_length(key),
            order: index as u32,
        });
    }
}

fn skill_source(path: &std::path::Path) -> &'static str {
    if path.starts_with("builtin") {
        return "Built-in";
    }
    if path.is_absolute() {
        return "Global";
    }
    "Workspace / configured"
}

fn skill_invocation(
    enabled: bool,
    user_visible: bool,
    model_invocable: bool,
    description: &str,
) -> &'static str {
    if !enabled {
        return "inactive";
    }
    if description.starts_with("Unavailable:") {
        return "unavailable";
    }
    if model_invocable {
        return "agent";
    }
    if user_visible { "manual" } else { "inactive" }
}

fn push_skills(config: &Config, entries: &mut Vec<Setting>) {
    let resources = crate::resources::Resources::new(config.clone());
    match resources.skill_inventory() {
        Ok(skills) => {
            for (index, skill) in skills.into_iter().enumerate() {
                let source = skill_source(&skill.path);
                let preference = resources.skill_preference(&skill.name);
                let invocation = skill_invocation(
                    preference.enabled,
                    preference.user_visible,
                    skill.model_invocable,
                    &skill.description,
                );
                entries.push(Setting {
                key: format!("skills.{}.invocation", skill.name),
                group: settings::GROUP_AI.into(),
                value: Value::String(invocation.into()), saved: None, source: source.into(),
                scope: "user default".into(), application: "current runtime".into(),
                restriction: Some("Effective invocation is determined by the running configuration, frontmatter, and file verification. It is not a file-access permission.".into()),
                choices: vec![], kind: "read-only".into(),
                description: "Current invocation access. Saved preferences apply at the next trusted launch. File-reading tools have separate sandbox and approval rules.".into(),
                default: Value::Null, max_length: 0,
                order: index as u32 * 4 + 3, confirmation: None,
            });
                for (field, value, label) in [
                    ("enabled", preference.enabled, "Active"),
                    ("user_visible", preference.user_visible, "User visible"),
                    (
                        "agent_visible",
                        preference.agent_visible,
                        "Visible to agent",
                    ),
                ] {
                    entries.push(Setting {
                key: format!("skills.{}.{field}", skill.name),
                group: settings::GROUP_AI.into(),
                value: Value::Bool(value), saved: None, source: source.into(),
                scope: "user default".into(), application: "next trusted launch".into(),
                restriction: None, choices: vec![], kind: "boolean".into(),
                description: format!("{} — {label} [{source}]. Visibility never overrides explicit invocation requirements. {}", skill.name, skill.description),
                default: Value::Bool(field != "agent_visible"), max_length: 64,
                order: index as u32 * 4 + match field { "agent_visible" => 1, "user_visible" => 2, _ => 0 }, confirmation: None,
            });
                }
            }
        }
        Err(error) => entries.push(Setting {
            key: "skills.discovery_error".into(),
            group: settings::GROUP_AI.into(),
            value: Value::String(error.to_string()),
            saved: None,
            source: "discovery".into(),
            scope: "user default".into(),
            application: "reload after repair".into(),
            restriction: Some("Repair the skill files or permissions before discovery.".into()),
            choices: vec![],
            kind: "string".into(),
            description: "Skill discovery failed. No permissions were bypassed.".into(),
            default: Value::Null,
            max_length: 4096,
            order: 0,
            confirmation: None,
        }),
    }
}

fn push_git(config: &Config, entries: &mut Vec<Setting>) {
    use crate::git_identity::{self, Source};
    let resolved = git_identity::resolve(&config.workspace, &config.git);
    let source = |source: Option<Source>| match source {
        Some(Source::Local) => "inherited from local",
        Some(Source::Global) => "inherited from global",
        None => "inherit (not configured)",
    };
    for (index, (key, value, origin, overridden)) in [
        (
            "git.name",
            config.git.name.clone(),
            resolved.name_inherited.as_ref().map(|v| v.source),
            config.git.name.is_some(),
        ),
        (
            "git.email",
            config.git.email.clone(),
            resolved.email_inherited.as_ref().map(|v| v.source),
            config.git.email.is_some(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        entries.push(Setting {
            key: key.into(),
            group: settings::GROUP_GENERAL.into(),
            value: value.map(Value::String).unwrap_or(Value::Null),
            saved: None,
            source: if overridden {
                "agent override".into()
            } else {
                source(origin).into()
            },
            scope: "user default".into(),
            application: "next agent shell restart".into(),
            restriction: None,
            choices: vec![],
            kind: "text".into(),
            description: format!(
                "{} Resolved value: {}.",
                settings::description(key),
                if key == "git.name" {
                    resolved.name.as_deref()
                } else {
                    resolved.email.as_deref()
                }
                .filter(|value| !value.is_empty())
                .unwrap_or("empty or unavailable")
            ),
            default: Value::Null,
            max_length: settings::max_length(key),
            order: index as u32,
            confirmation: None,
        });
    }
}

fn push_interface(entries: &mut Vec<Setting>) {
    for key in settings::INTERFACE_KEYS {
        let default = settings::default_value(key);
        entries.push(Setting {
            key: key.into(),
            group: settings::GROUP_INTERFACE.into(),
            value: default.clone(),
            saved: None,
            source: "default".into(),
            scope: "user default".into(),
            application: "immediate after Apply".into(),
            restriction: None,
            choices: settings::choices(key),
            kind: settings::kind(key).into(),
            description: settings::description(key).into(),
            default,
            max_length: settings::max_length(key),
            order: settings::order(key),
            confirmation: None,
        });
    }
}

/// Configuration keys the settings page leaves out. A row for one of these
/// either duplicates an authoritative row or shows a switch that no code reads,
/// so the page would mislead instead of inform. The configuration file still
/// accepts all of them.
pub const HIDDEN_KEYS: [&str; 4] = [
    // `path-permissions.json` owns writable roots, so the File Permissions row
    // is the only editor and the two lists cannot disagree.
    "writable_roots",
    // Legacy approval switch. Nothing reads it, and `permission_mode` decides.
    "tool_approvals",
    // Summary of the seven `default_models.*` rows on the Auth & Models tab.
    "default_models",
    // Compatibility override of `context_prune.max_chars`. It wins silently, so
    // a second read-only row would hide the real control.
    "stale_tool_chars",
];

pub fn inventory(config: &Config) -> Snapshot {
    let values = serde_json::to_value(config).expect("serializable configuration");
    let mut entries: Vec<Setting> = settings::CONFIG_KEYS
        .into_iter()
        .filter(|key| !key.starts_with("git.") && !HIDDEN_KEYS.contains(key))
        .map(|key| config_entry(config, &values, key))
        .collect();
    push_git(config, &mut entries);
    push_default_models(config, &mut entries);
    push_proxy(config, &mut entries);
    push_skills(config, &mut entries);
    push_interface(&mut entries);
    push_path_permissions(config, &mut entries);
    for (order, name) in spore_protocol::extensions::NAMES.into_iter().enumerate() {
        let key = format!("extensions.{name}");
        let enabled = Setting {
            group: settings::GROUP_EXTENSIONS.into(),
            value: Value::Bool(config.extensions.enabled(name)),
            saved: None,
            source: "active configuration".into(),
            scope: "user default".into(),
            application: "applies now; automatic installation runs at startup".into(),
            restriction: None,
            choices: vec![],
            confirmation: None,
            kind: "boolean".into(),
            description: spore_protocol::extensions::description(name).into(),
            default: Value::Bool(true),
            max_length: 0,
            order: order as u32,
            key: key.clone(),
        };
        entries.push(Setting {
            key: format!("{key}.installed"),
            value: Value::Bool(crate::extensions::installed(name, &config.workspace)),
            kind: "status".into(),
            restriction: Some("Installation status is read-only. Use i to install.".into()),
            default: Value::Null,
            ..enabled.clone()
        });
        entries.push(enabled);
    }
    Snapshot {
        revision: 0,
        entries,
    }
}
