//! Closed settings schema. Updates never contain authentication input.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Tools that are always advertised with an eager schema. The tool list shows
/// them under the `Minimal` heading.
pub const MINIMAL_TOOL_CHOICES: [&str; 7] =
    ["read", "search", "write", "edit", "bash", "jobs", "service"];
/// Tools that need `discover_tools` before their schema is advertised. The tool
/// list shows them under the `Optional` heading, with `discover_tools` first.
pub const OPTIONAL_TOOL_CHOICES: [&str; 15] = [
    "discover_tools",
    "ast_search",
    "lsp",
    "debugger",
    "browser",
    "code_worker",
    "delegate",
    "checks",
    "ask_user_question",
    "todo",
    "runtime_contract",
    "mcp",
    "web_search",
    "url_context",
    "resources",
];
/// Every offered tool: the minimal names first, then `discover_tools`, then the
/// other optional names. Validation and `choices("tools")` use this order.
pub const TOOL_CHOICES: [&str; 22] = [
    "read",
    "search",
    "write",
    "edit",
    "bash",
    "jobs",
    "service",
    "discover_tools",
    "ast_search",
    "lsp",
    "debugger",
    "browser",
    "code_worker",
    "delegate",
    "checks",
    "ask_user_question",
    "todo",
    "runtime_contract",
    "mcp",
    "web_search",
    "url_context",
    "resources",
];

/// Tools a fresh installation enables. The settings UI shows the same set as
/// the Default profile, and the harness uses it for `Config::default()`.
pub const DEFAULT_TOOLS: [&str; 11] = [
    "read",
    "search",
    "write",
    "edit",
    "bash",
    "jobs",
    "service",
    "discover_tools",
    "web_search",
    "ask_user_question",
    "resources",
];

/// MCP call names follow `mcp__<server>__<tool>` with bounded characters.
fn mcp_tool(name: &str) -> bool {
    name.strip_prefix("mcp__").is_some_and(|rest| {
        rest.split_once("__").is_some_and(|(server, tool)| {
            !server.is_empty()
                && server.len() <= 64
                && tool.len() <= 64
                && !tool.is_empty()
                && !server.contains("__")
                && server
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && tool
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
    })
}

/// Settings tabs, in display order. The new `Sandbox` tab owns the execution
/// backend and its mounts, so a reader does not look for them under the model
/// capabilities.
pub const GROUPS: [&str; 8] = [
    "General",
    "Auth & Models",
    "AI Capabilities",
    "Sandbox",
    "Interface",
    "Compaction",
    "API Proxy",
    "Extensions",
];
pub const GROUP_GENERAL: &str = GROUPS[0];
pub const GROUP_AUTH: &str = GROUPS[1];
pub const GROUP_AI: &str = GROUPS[2];
pub const GROUP_SANDBOX: &str = GROUPS[3];
pub const GROUP_INTERFACE: &str = GROUPS[4];
pub const GROUP_COMPACTION: &str = GROUPS[5];
pub const GROUP_API_PROXY: &str = GROUPS[6];
pub const GROUP_EXTENSIONS: &str = GROUPS[7];
pub const RESETTABLE: [&str; 60] = [
    "agent_backend",
    "extensions.typst",
    "extensions.ouro",
    "interface.composer_mode",
    "interface.composer_line_numbers",
    "pinned_model",
    "api_proxy.port",
    "api_proxy.provider_model",
    "api_proxy.reasoning_level",
    "api_proxy.compatibility",
    "api_proxy.max_body_bytes",
    "default_models.primary",
    "default_models.secondary",
    "default_models.tertiary",
    "default_models.quaternary",
    "default_models.quinary",
    "default_models.senary",
    "default_models.septenary",
    "provider",
    "fallback",
    "adhd",
    "model",
    "backend",
    "mode",
    "permission_mode",
    "tools",
    "defer_optional_tools",
    "delegation_enabled",
    "max_subagents",
    "reasoning_effort",
    "interface.colors",
    "interface.theme",
    "interface.tool_details",
    "interface.footer_details",
    "interface.status_preset",
    "interface.status_segments",
    "provider_retries",
    "provider_rotation",
    "auto_continue_on_quota",
    "job_budget_ms",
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
    "git.name",
    "git.email",
];

/// Default age at which an idle session journal becomes eligible for deletion.
/// Seven days keeps a week of sessions without unbounded growth.
pub const DEFAULT_SESSION_RETENTION_DAYS: u64 = 7;
/// Default limit for the scratch of one session: 10 GiB. Zero means no limit.
pub const DEFAULT_SANDBOX_SCRATCH_MB: u64 = 10_240;
/// Default cap for one archived tool output. Model context never reads archived
/// records, so the stored text is display-only.
pub const DEFAULT_ARCHIVED_TOOL_LIMIT_KB: u64 = 32;
/// Keys owned by the Storage section. Both apply to the next automatic cleanup
/// and to an explicit `/storage clean`.
pub const STORAGE_KEYS: [&str; 2] = ["session_retention_days", "archived_tool_limit_kb"];

/// The bounded number fields of the `quota` object, in edit order.
pub const QUOTA_FIELDS: [&str; 4] = ["max_processes", "memory_bytes", "cpu_millis", "tmp_bytes"];

pub const DEFAULT_MODEL_KEYS: [&str; 7] = [
    "default_models.primary",
    "default_models.secondary",
    "default_models.tertiary",
    "default_models.quaternary",
    "default_models.quinary",
    "default_models.senary",
    "default_models.septenary",
];

pub const CONFIG_KEYS: [&str; 65] = [
    "pinned_model",
    "workspace",
    "backend",
    "container_image",
    "quota",
    "sandbox_scan_limit",
    "sandbox_network",
    "sandbox_ssh_agent",
    "sandbox_read_only_home",
    "sandbox_cpu_cores",
    "sandbox_memory_mb",
    "sandbox_scratch_mb",
    "credentials_aws",
    "credentials_gcloud",
    "credentials_kubernetes",
    "mode",
    "permission_mode",
    "auto_resume",
    "profile",
    "provider",
    "default_models",
    "fallback",
    "adhd",
    "provider_retries",
    "provider_rotation",
    "auto_continue_on_quota",
    "job_budget_ms",
    "reasoning_effort",
    "compact_reserve_tokens",
    "compact_threshold_percent",
    "compact_after_tokens",
    "compact_keep_recent_tokens",
    "compact_summary_tokens",
    "context_prune",
    "stale_tool_chars",
    "instruction_files",
    "deferred_tools",
    "defer_optional_tools",
    "web_network",
    "tool_approvals",
    "resources",
    "model",
    "roles",
    "endpoint",
    "read_only_roots",
    "writable_roots",
    "shell_environment",
    "shell_home",
    "state_dir",
    "session_retention_days",
    "archived_tool_limit_kb",
    "git.name",
    "git.email",
    "tools",
    "delegation_enabled",
    "max_subagents",
    "prewalk",
    "prewalk_into",
    "advisor",
    "modules",
    "project_trust",
    "post_edit_diagnostics",
    "background_checks",
    "script",
    "agent_backend",
];
/// Settings the server reads once while it starts. A change to one of these only
/// takes effect in a fresh process, so the server restarts itself to apply it.
/// `state_dir` is deliberately absent: the resumed session name does not exist in
/// the new directory, so a restart would fail instead of applying the change.
pub const RESTART_KEYS: [&str; 55] = [
    "agent_backend",
    "git.name",
    "git.email",
    "pinned_model",
    "default_models",
    "workspace",
    "backend",
    "container_image",
    "quota",
    "sandbox_scan_limit",
    "sandbox_network",
    "sandbox_ssh_agent",
    "sandbox_read_only_home",
    "sandbox_cpu_cores",
    "sandbox_memory_mb",
    "sandbox_scratch_mb",
    "credentials_aws",
    "credentials_gcloud",
    "credentials_kubernetes",
    "permission_mode",
    "auto_resume",
    "profile",
    "provider",
    "fallback",
    "adhd",
    "provider_retries",
    "provider_rotation",
    "auto_continue_on_quota",
    "reasoning_effort",
    // The context manager is built once, so pruning policy changes need a new process too.
    "context_prune",
    "stale_tool_chars",
    "instruction_files",
    "deferred_tools",
    "defer_optional_tools",
    "web_network",
    "tool_approvals",
    "resources",
    "model",
    "roles",
    "endpoint",
    "read_only_roots",
    "writable_roots",
    "shell_environment",
    "shell_home",
    "tools",
    "delegation_enabled",
    "max_subagents",
    "prewalk",
    "prewalk_into",
    "advisor",
    "modules",
    "project_trust",
    "post_edit_diagnostics",
    "background_checks",
    "script",
];
/// Changed settings a fresh process must pick up, in sorted order.
pub fn restart_keys(changes: &BTreeMap<String, Value>) -> Vec<String> {
    changes
        .keys()
        .filter(|key| {
            key.starts_with("skills.")
                || RESTART_KEYS.contains(&key.as_str())
                || DEFAULT_MODEL_KEYS.contains(&key.as_str())
        })
        .cloned()
        .collect()
}
pub const INTERFACE_KEYS: [&str; 8] = [
    "interface.composer_mode",
    "interface.composer_line_numbers",
    "interface.colors",
    "interface.theme",
    "interface.tool_details",
    "interface.footer_details",
    "interface.status_preset",
    "interface.status_segments",
];

/// Selectable palettes. `none` and `ascii` both disable color; `ascii` also
/// selects portable markers. `custom` reads the bounded palette file.
pub const THEME_CHOICES: [&str; 6] = ["dark", "light", "system", "none", "ascii", "custom"];
/// Built-in status-line presets.
pub const STATUS_PRESETS: [&str; 4] = ["compact", "full", "minimal", "custom"];
/// Allowed model/metrics segments. Rendering keeps this stable order. Git and
/// workspace are fixed location fields on the first footer row and are not
/// selectable here.
pub const STATUS_SEGMENTS: [&str; 10] = [
    "mode",
    "provider",
    "model",
    "quota",
    "cache_hit",
    "ctx",
    "cache",
    "tokens",
    "rate",
    "cost",
];
/// Accepted custom-list aliases, canonicalized before validation and render.
pub const STATUS_SEGMENT_ALIASES: [(&str, &str); 8] = [
    ("context", "ctx"),
    ("cache-hit", "cache_hit"),
    ("cachehit", "cache_hit"),
    ("cache-read", "cache"),
    ("cache-write", "cache"),
    ("cached", "cache"),
    ("throughput", "rate"),
    ("tps", "rate"),
];
/// Segments in the default compact preset. The custom list is user-owned.
pub const DEFAULT_STATUS_SEGMENTS: [&str; 8] = [
    "mode",
    "model",
    "quota",
    "cache_hit",
    "ctx",
    "tokens",
    "rate",
    "cost",
];

/// Resolve a canonical segment name or a documented alias. Unknown names are
/// rejected so a custom list cannot silently reference a segment that the
/// renderer does not own.
pub fn canonical_status_segment(name: &str) -> Option<&'static str> {
    let name = name.trim().to_ascii_lowercase();
    if let Some(segment) = STATUS_SEGMENTS.iter().find(|candidate| **candidate == name) {
        return Some(*segment);
    }
    STATUS_SEGMENT_ALIASES
        .iter()
        .find_map(|(alias, canonical)| (*alias == name).then_some(*canonical))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub revision: u64,
    pub changes: BTreeMap<String, Value>,
}
impl Update {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.changes.is_empty() || self.changes.len() > 16 {
            return Err("expected 1 to 16 settings");
        }
        for (key, value) in &self.changes {
            // A null value removes a saved override and restores the factory default.
            if value.is_null() {
                if RESETTABLE.contains(&key.as_str()) {
                    continue;
                }
                return Err("this setting has no restorable default");
            }
            let valid = match key.as_str() {
                k if k.starts_with("skills.") => valid_skill_flag(k, value),
                k if crate::api_proxy::KEYS.contains(&k) => crate::api_proxy::valid_value(k, value),
                k if DEFAULT_MODEL_KEYS.contains(&k) => valid_default_model(value),
                "agent_backend" => value.as_str().is_some_and(|v| {
                    [
                        "spore-slim",
                        "spore-regular",
                        "pi-rewrite",
                        "pi-native",
                        "spore-native",
                    ]
                    .contains(&v)
                }),
                "provider" => value.as_str().is_some_and(crate::providers::is_known),
                "model" => value.as_str().is_some_and(|v| {
                    !v.is_empty()
                        && v.len() <= max_length("model")
                        && !v.chars().any(char::is_control)
                }),
                "pinned_model" => valid_pinned_model(value),
                "git.name" => valid_git_name(value),
                "git.email" => valid_git_email(value),
                "fallback" => valid_fallback(value),
                "reasoning_effort" => value.as_str().is_some_and(|level| {
                    ["none", "minimal", "low", "medium", "high", "xhigh", "max"].contains(&level)
                }),
                "extensions.typst" | "extensions.ouro" | "adhd" => value.is_boolean(),
                "backend" => value
                    .as_str()
                    .is_some_and(|v| ["none", "bubblewrap", "docker", "podman"].contains(&v)),
                "mode" => value.as_str().is_some_and(|v| ["ask", "act"].contains(&v)),
                "permission_mode" => value
                    .as_str()
                    .is_some_and(|v| ["strict", "guarded", "permissive", "yolo"].contains(&v)),
                "delegation_enabled" => value.is_boolean(),
                "job_budget_ms" => value.is_u64() || value.is_null(),
                "defer_optional_tools" => value.is_boolean(),
                "sandbox_network" | "sandbox_ssh_agent" => value.is_boolean(),
                "web_network" => value.is_boolean(),
                "sandbox_read_only_home" => value.is_boolean(),
                "sandbox_cpu_cores" => value.as_u64().is_some_and(|v| v <= 256),
                "sandbox_memory_mb" => value
                    .as_u64()
                    .is_some_and(|v| v == 0 || (64..=1_048_576).contains(&v)),
                "sandbox_scratch_mb" => value
                    .as_u64()
                    .is_some_and(|v| v == 0 || (64..=16_777_216).contains(&v)),
                "credentials_aws" | "credentials_gcloud" | "credentials_kubernetes" => {
                    value.is_boolean()
                }
                "read_only_roots" => valid_read_only_roots(value),
                "writable_roots" => valid_read_only_roots(value),
                // Trusted config-file and launch-flag configuration only.
                "shell_environment" | "shell_home" => false,
                "max_subagents" => value.as_u64().is_some_and(|v| (1..=8).contains(&v)),
                "quota" => value.as_object().is_some_and(|quota| {
                    quota.iter().all(|(field, number)| {
                        QUOTA_FIELDS.contains(&field.as_str())
                            && number.as_u64().is_some_and(|number| number > 0)
                    })
                }),
                "session_retention_days" => value.as_u64().is_some_and(|v| v <= 365),
                "archived_tool_limit_kb" => value.as_u64().is_some_and(|v| v <= 1_024),
                "compact_reserve_tokens" => value.as_u64().is_some_and(|v| v <= 1_000_000),
                "compact_threshold_percent" => {
                    value.as_u64().is_some_and(|v| (1..=100).contains(&v))
                }
                "compact_after_tokens" => value.as_u64().is_some_and(|v| v <= 1_000_000),
                "compact_keep_recent_tokens" => value.as_u64().is_some_and(|v| v <= 1_000_000),
                "compact_summary_tokens" => value.as_u64().is_some_and(|v| v <= 32_768),
                "provider_rotation" | "auto_continue_on_quota" => value.is_boolean(),
                "tools" => valid_tools(value),
                "modules" => valid_modules(value),
                "interface.composer_mode" => value
                    .as_str()
                    .is_some_and(|mode| matches!(mode, "default" | "vim")),
                "interface.theme" => value
                    .as_str()
                    .is_some_and(|theme| THEME_CHOICES.contains(&theme)),
                "interface.status_preset" => value
                    .as_str()
                    .is_some_and(|preset| STATUS_PRESETS.contains(&preset)),
                "interface.status_segments" => valid_status_segments(value),
                k if INTERFACE_KEYS.contains(&k) => value.is_boolean(),
                _ => false,
            };
            if !valid {
                return Err("unknown, read-only, or invalid setting");
            }
        }
        Ok(())
    }
}

fn valid_skill_flag(key: &str, value: &Value) -> bool {
    key.strip_prefix("skills.")
        .and_then(|key| key.rsplit_once('.'))
        .is_some_and(|(name, field)| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                && ["enabled", "agent_visible", "user_visible"].contains(&field)
        })
        && value.is_boolean()
}

fn valid_git_name(value: &Value) -> bool {
    value.as_str().is_some_and(|name| {
        let name = name.trim();
        name.len() <= 256 && !name.chars().any(char::is_control) && !name.contains('\0')
    })
}

fn valid_git_email(value: &Value) -> bool {
    value.as_str().is_some_and(|email| {
        let email = email.trim();
        email.is_empty()
            || email.len() <= 254
                && !email.chars().any(|c| c.is_whitespace() || c.is_control())
                && email.split_once('@').is_some_and(|(local, domain)| {
                    !local.is_empty() && !domain.is_empty() && !domain.contains('@')
                })
    })
}

fn valid_pinned_model(value: &Value) -> bool {
    value.as_str().is_some_and(|v| {
        v.len() <= 512
            && !v.chars().any(char::is_control)
            && v.split_once('/').is_some_and(|(provider, model)| {
                crate::providers::is_known(provider) && !model.is_empty() && model.len() <= 256
            })
    })
}

fn valid_fallback(value: &Value) -> bool {
    value.as_str().is_some_and(|v| {
        !v.is_empty()
            && v.len() <= max_length("fallback")
            && v.split_once('/').is_some_and(|(provider, model)| {
                !provider.is_empty() && !model.is_empty() && !v.chars().any(char::is_control)
            })
    })
}

fn valid_read_only_roots(value: &Value) -> bool {
    value.as_array().is_some_and(|roots| {
        roots.len() <= 32
            && roots.iter().enumerate().all(|(index, root)| {
                root.as_str().is_some_and(|path| {
                    !path.is_empty()
                        && path.len() <= 4096
                        && std::path::Path::new(path).is_absolute()
                        && !path.chars().any(char::is_control)
                        && !roots[..index].contains(root)
                })
            })
    })
}

fn valid_tools(value: &Value) -> bool {
    value.as_array().is_some_and(|v| {
        let has = |name: &str| v.iter().any(|tool| tool == name);
        v.len() <= 64
            && (!has("checks") || (has("jobs") && has("bash")))
            && (!(has("jobs") || has("service")) || has("bash"))
            && v.iter().enumerate().all(|(i, t)| {
                t.as_str()
                    .is_some_and(|s| TOOL_CHOICES.contains(&s) || mcp_tool(s))
                    && !v[..i].contains(t)
            })
    })
}

fn valid_modules(value: &Value) -> bool {
    value.as_array().is_some_and(|modules| {
        modules.len() <= 32
            && modules.iter().enumerate().all(|(index, module)| {
                module.as_str().is_some_and(|name| {
                    !name.is_empty()
                        && name.len() <= 64
                        && name.bytes().all(|byte| {
                            byte.is_ascii_lowercase()
                                || byte.is_ascii_digit()
                                || b"_-".contains(&byte)
                        })
                        && !modules[..index].contains(module)
                })
            })
    })
}

fn valid_status_segments(value: &Value) -> bool {
    let Some(segments) = value.as_array() else {
        return false;
    };
    if segments.len() > STATUS_SEGMENTS.len() {
        return false;
    }
    let mut seen = 0u32;
    segments.iter().all(|segment| {
        segment
            .as_str()
            .and_then(canonical_status_segment)
            .and_then(|name| {
                STATUS_SEGMENTS
                    .iter()
                    .position(|candidate| *candidate == name)
            })
            .is_some_and(|index| {
                let bit = 1u32 << index;
                let fresh = seen & bit == 0;
                seen |= bit;
                fresh
            })
    })
}

fn valid_default_model(value: &Value) -> bool {
    let Some(route) = value.as_object() else {
        return false;
    };
    route
        .keys()
        .all(|key| ["provider", "model", "thinking"].contains(&key.as_str()))
        && route
            .get("provider")
            .and_then(Value::as_str)
            .is_some_and(crate::providers::is_known)
        && route
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| {
                !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control)
            })
        && route.get("thinking").is_none_or(|thinking| {
            thinking.is_null()
                || thinking.as_str().is_some_and(|level| {
                    ["none", "minimal", "low", "medium", "high", "xhigh", "max"].contains(&level)
                })
        })
}

/// Renders one setting value for a single row. Model routes keep their short
/// `provider/model - thinking` form and every object renders as `Name: value`
/// pairs, so no row ever shows raw JSON text.
pub fn display_value(value: &Value) -> String {
    match value {
        Value::Null => "none".into(),
        Value::String(text) => text.clone(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::Array(items) => {
            if items.is_empty() {
                "none".into()
            } else {
                items
                    .iter()
                    .map(display_value)
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Value::Object(fields) => {
            if fields.get("provider").is_some_and(Value::is_string)
                && fields.get("model").is_some_and(Value::is_string)
            {
                return format!(
                    "{}/{} - {}",
                    fields["provider"].as_str().unwrap_or_default(),
                    fields["model"].as_str().unwrap_or_default(),
                    fields
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or("default")
                );
            }
            if fields.is_empty() {
                return "none".into();
            }
            fields
                .iter()
                .map(|(name, value)| format!("{name}: {}", display_value(value)))
                .collect::<Vec<_>>()
                .join(" · ")
        }
    }
}

pub fn kind(key: &str) -> &'static str {
    match key {
        "extensions.typst" | "extensions.ouro" => "boolean",
        "api_proxy.port" => "number",
        "api_proxy.provider_model" | "pinned_model" => "model-route",
        "api_proxy.compatibility" | "api_proxy.reasoning_level" => "enum",
        "api_proxy.max_body_bytes" => "number",
        k if DEFAULT_MODEL_KEYS.contains(&k) => "model-route",
        "agent_backend" | "provider" | "backend" | "mode" | "permission_mode"
        | "reasoning_effort" => "enum",
        "model" | "fallback" => "text",
        "git.name" | "git.email" => "text",
        "tools" => "list",
        "modules" => "list",
        "quota" => "quota",
        "read_only_roots" => "list",
        "writable_roots" => "list",
        "max_subagents"
        | "compact_reserve_tokens"
        | "compact_threshold_percent"
        | "compact_after_tokens"
        | "compact_keep_recent_tokens"
        | "compact_summary_tokens" => "number",
        "job_budget_ms" => "number",
        "delegation_enabled"
        | "auto_resume"
        | "adhd"
        | "provider_rotation"
        | "auto_continue_on_quota"
        | "sandbox_network"
        | "sandbox_ssh_agent"
        | "web_network"
        | "sandbox_read_only_home"
        | "credentials_aws"
        | "credentials_gcloud"
        | "credentials_kubernetes"
        | "defer_optional_tools" => "boolean",
        "session_retention_days" | "archived_tool_limit_kb" => "number",
        "sandbox_cpu_cores" | "sandbox_memory_mb" | "sandbox_scratch_mb" => "number",
        "interface.theme" | "interface.status_preset" | "interface.composer_mode" => "enum",
        "interface.status_segments" => "list",
        "shell_environment" | "shell_home" => "read-only",
        k if INTERFACE_KEYS.contains(&k) => "boolean",
        k if k.starts_with("auth.") => "status",
        _ => "read-only",
    }
}

pub fn description(key: &str) -> &'static str {
    match key {
        "agent_backend" => {
            "Select the agent backend independently of the sandbox. Saving replaces all component overrides and restarts Spore when turns and jobs finish. spore-slim runs in Rust without Pi or Node installed."
        }
        "pinned_model" => {
            "Force all model calls to this provider/model, without automatic route switching even on quota exhaustion. Auto uses the ordered defaults. Press x to reset to auto."
        }
        k if DEFAULT_MODEL_KEYS.contains(&k) => {
            "Ordered session default: provider/model and thinking. Exhaust accounts for this provider on quota rejection before trying the next route."
        }
        "provider" => {
            "Model provider route. Subscription and API routes keep separate credentials."
        }
        "model" => "Model identity for the selected route. Empty values are refused.",
        "fallback" => {
            "Optional provider/model route used when the primary route is unavailable. Use provider/model."
        }
        "adhd" => {
            "Append compact ADHD-friendly presentation rules to the system prompt. Presentation only; safety and project instructions still apply."
        }
        "backend" => {
            "Default backend for sessions without a stored choice. Use /sandbox to set only the current session. none has no isolation; Bubblewrap isolates files and network."
        }
        "sandbox_network" => {
            "Bubblewrap shares host networking by default. Disable this to run sandboxed tools without network access. Separate from web_network, which controls web tool access."
        }
        "sandbox_ssh_agent" => {
            "Expose the host SSH agent to sandbox commands. Commands can authenticate and sign with loaded keys; private keys are not exposed. This access is not GitHub-scoped. Disabled by default; applies on the restart that Apply performs."
        }
        "web_network" => {
            "Server egress for the web_search and url_context tools. Separate from sandbox_network, which controls shell network access. Queries and URLs go to public servers, so do not submit secrets. Applies on the restart that Apply performs."
        }
        "sandbox_read_only_home" => {
            "Mount the host HOME read-only at its real path so other repositories are readable, and set HOME to that path. A tool config that holds an absolute path under the home then resolves. The current workspace stays writable at its host path and at /workspace. Spore state stays readable; the account store and known credential paths are masked. Not available with the none backend."
        }
        "sandbox_cpu_cores" => {
            "Maximum CPU cores one shell command may use. Zero keeps every core this process may use. The limit is a CPU affinity mask, so a build cannot spread over all cores."
        }
        "sandbox_scratch_mb" => {
            "Maximum disk space for the private scratch of one session, in mebibytes. Zero means no limit. The host measures the allocated size every two seconds while a command runs and ends the command with a named error when the total passes the limit. This is a guard against a runaway command and not a hard ceiling. A fast writer can pass the limit by a large margin before the next check: a test that wrote 1500 MiB against a 64 MiB limit ended with the whole file on disk. A file that a process deleted and still holds open is not counted. The scratch is the private /tmp and the output directory of the sandbox. Project files and build directories inside the project are not counted."
        }
        "sandbox_memory_mb" => {
            "Maximum memory one shell command may use, in mebibytes. Zero means no limit. The limit uses a cgroup v2 memory bound, so the kernel stops the work instead of the host running out of memory. A host without a delegated cgroup refuses the command instead of ignoring the limit."
        }
        "credentials_aws" => {
            "Let the agent read the AWS shared credentials and config files under the home directory. The access key and secret become model context, and any shell command can read them. Turn this off when the work is done."
        }
        "credentials_gcloud" => {
            "Let the agent read the Google Cloud application default credentials under the home directory. The refresh token becomes model context, and any shell command can read it. Turn this off when the work is done."
        }
        "credentials_kubernetes" => {
            "Let the agent read the Kubernetes client configuration under the home directory. The cluster credentials become model context, and any shell command can read them. Turn this off when the work is done."
        }
        "read_only_roots" => {
            "Additional absolute host paths exposed read-only inside the sandbox. They become readable to sandboxed tools; mount only directories that are safe to read."
        }
        "writable_roots" => {
            "Additional absolute host paths that stay writable inside the sandbox, mounted at the same path as on the host. The project files are writable, and .git/hooks, .git/config, and .spore stay read-only. The none backend ignores the mount and keeps the guard rules."
        }
        "shell_environment" => {
            "Explicit allowlisted environment map for child shell commands, including build caches and toolchain paths such as PATH, GOPATH, GOMODCACHE, GOCACHE, GOTMPDIR, and GOROOT. The provider process environment is never inherited, and secret-bearing names are refused. Set only through a trusted configuration file or launch flags."
        }
        "shell_home" => {
            "Stable per-trial HOME and TMPDIR for shell commands under the none backend. Must be an absolute, state-owned path; the default is a private directory inside the session state. Set only through a trusted configuration file or launch flags."
        }
        "session_retention_days" => {
            "Sessions untouched for this many days are deleted with their images, jobs, and shell scratch at startup. 7 days is the default; 0 keeps every session."
        }
        "archived_tool_limit_kb" => {
            "Tool output text in archived pages is truncated to this many kilobytes. 32 KB is the default; 0 keeps every archived output. Model context is never read from archived pages, so only the page display changes."
        }
        "git.name" => {
            "Git author and committer name. Inherit (Default) reads local user.name, then global. Empty disables inheritance and may prevent commits. Custom sets a name."
        }
        "git.email" => {
            "Git author and committer email. Inherit (Default) reads local user.email, then global. Empty exports an empty email. Custom sets an address. Name and Email are independent."
        }
        "mode" => "ASK restricts mutations. ACT permits the enabled write and execution tools.",
        "permission_mode" => {
            "Deterministic launch posture: strict hard-ASK, guarded guard decisions, permissive current ACT, or yolo unattended ACT without approvals. Unset keeps the resolved mode and approvals."
        }
        "auto_resume" => {
            "On an empty interactive start, resume the newest message-bearing session for the current workspace. Use --no-auto-resume to opt out."
        }
        "profile" => {
            "Named launch preset: default, minimal, review, benchmark, or yolo. Set only at launch."
        }
        "tools" => {
            "Enabled tools, applied by the restart that a saved change triggers. Mutation tools require ACT or approval."
        }
        "compact_reserve_tokens" => {
            "Token headroom kept below the model window before automatic compaction. Zero uses the full window."
        }
        "compact_threshold_percent" => {
            "Compact after this relative percentage of the model context window is used. Higher values delay compaction; 100 waits until the window is full."
        }
        "compact_after_tokens" => {
            "Compact at this absolute prompt-token threshold, independent of the model window. Zero disables the absolute trigger."
        }
        "compact_keep_recent_tokens" => {
            "Recent agent and tool context kept after a checkpoint. This is a separate budget from the total post-compaction size."
        }
        "compact_summary_tokens" => {
            "Maximum output tokens for one historical summary. Split interactions use at most 8000."
        }
        "context_prune" => {
            "Reduce old successful tool-result text in the model view. Durable history is unchanged."
        }
        "delegation_enabled" => {
            "Allow bounded child agents in private workspace copies. Child results need review."
        }
        "max_subagents" => {
            "Maximum concurrent subagents besides the orchestrator, from 1 to 8. Default 2."
        }
        "defer_optional_tools" => {
            "Keep optional built-in tool schemas hidden until discover_tools loads them for the session."
        }
        "roles" => {
            "Explicit provider/model routes for named model roles. Credentials and billing routes stay separate."
        }
        "prewalk" => {
            "Prewalk mode: off, auto, or on. Auto switches at the first edit after a plan exists. Set only at launch."
        }
        "prewalk_into" => {
            "Model role selected by prewalk. It must be configured when prewalk is not off."
        }
        "advisor" => {
            "Optional passive advisor role. The advisor cannot use tools or grant permissions."
        }
        "workspace" => "Project root for tools. Set only at launch.",
        "modules" => {
            "Compiled optional modules available to this build. Selected modules still need review and policy grants."
        }
        "state_dir" => "Private session and credential state. Set only at launch.",
        "interface.colors" => {
            "Master color switch. Off forces plain output regardless of the selected theme."
        }
        "interface.composer_mode" => {
            "Composer keys: default editing or Vim Normal, Insert, and Visual modes."
        }
        "interface.composer_line_numbers" => {
            "Show logical line numbers in the composer. Display only, never sent to the AI or copied with text."
        }
        "interface.theme" => {
            "Palette: dark, light, system, none, ascii, or custom. System uses terminal signals only."
        }
        "interface.tool_details" => "Expand tool details by default in the transcript.",
        "interface.footer_details" => "Show secondary project and session context in the footer.",
        "interface.status_preset" => {
            "Footer status density: compact, full, minimal, or a custom segment list."
        }
        "interface.status_segments" => {
            "Custom model/metrics segments in stable order: mode, provider, model, quota, cache_hit, ctx, cache, tokens, rate, cost. Git and workspace are fixed on the first footer row. Aliases such as context, cache-hit, throughput, and tps are accepted."
        }
        k if k.starts_with("auth.") => "Credential presence only. Secrets never enter settings.",
        _ => "Read-only launch configuration.",
    }
}

pub fn title(key: &str) -> String {
    let known = match key {
        "extensions.typst" => Some("Typst"),
        "extensions.ouro" => Some("Ouro"),
        "auth.codex" => Some("Codex"),
        "auth.claude" => Some("Claude"),
        "auth.commandcode" => Some("Command Code"),
        "auth.commandcode-sub" => Some("Command Code (subscription)"),
        "auth.openai" => Some("OpenAI"),
        "auth.anthropic" => Some("Anthropic"),
        "auth.opencode" => Some("opencode"),
        "auth.opencode-go" => Some("opencode-go"),
        "pinned_model" => Some("Pinned Model"),
        "default_models.primary" => Some("Primary"),
        "default_models.secondary" => Some("Secondary"),
        "default_models.tertiary" => Some("Tertiary"),
        "default_models.quaternary" => Some("Quaternary"),
        "default_models.quinary" => Some("Quinary"),
        "default_models.senary" => Some("Senary"),
        "default_models.septenary" => Some("Septenary"),
        "api_proxy.port" => Some("Port"),
        "api_proxy.provider_model" => Some("Provider model"),
        "api_proxy.reasoning_level" => Some("Reasoning level"),
        "api_proxy.compatibility" => Some("Provider compatibility"),
        "api_proxy.max_body_bytes" => Some("Body limit"),
        "permissions.deny_read" => Some("Blocked paths"),
        "permissions.deny_write" => Some("Read-only paths"),
        "permissions.allow_exceptions" => Some("Allowed exceptions"),
        "permissions.writable_roots" => Some("Extra writable roots"),
        "goals.manage" => Some("Goal templates"),
        "provider" => Some("Provider"),
        "model" => Some("Model"),
        "fallback" => Some("Fallback model"),
        "adhd" => Some("ADHD-friendly output"),
        "roles" => Some("Model roles"),
        "prewalk" => Some("Prewalk mode"),
        "prewalk_into" => Some("Prewalk role"),
        "advisor" => Some("Advisor"),
        "endpoint" => Some("API endpoint"),
        "agent_backend" => Some("Backend"),
        "backend" => Some("Default sandbox backend"),
        "sandbox_network" => Some("Sandbox network"),
        "sandbox_ssh_agent" => Some("Sandbox SSH agent"),
        "web_network" => Some("Web network"),
        "sandbox_read_only_home" => Some("Make home visible"),
        "mode" => Some("Tool mode"),
        "permission_mode" => Some("Permission mode"),
        "auto_resume" => Some("Auto-resume session"),
        "job_budget_ms" => Some("Job budget ms"),
        "compact_reserve_tokens" => Some("Compaction reserve tokens"),
        "compact_threshold_percent" => Some("Compaction threshold percent"),
        "compact_after_tokens" => Some("Compaction after tokens"),
        "compact_keep_recent_tokens" => Some("Recent context tokens"),
        "compact_summary_tokens" => Some("Summary output tokens"),
        "context_prune" => Some("Context pruning"),
        "profile" => Some("Launch profile"),
        "tools" => Some("Enabled tools"),
        "defer_optional_tools" => Some("Defer optional tools"),
        "modules" => Some("Modules"),
        "workspace" => Some("Workspace"),
        "state_dir" => Some("Session directory"),
        "session_retention_days" => Some("Keep sessions for (days)"),
        "archived_tool_limit_kb" => Some("Prune archived tools (KB)"),
        "git.name" => Some("Name"),
        "git.email" => Some("Email"),
        "sandbox_cpu_cores" => Some("Maximum CPU cores"),
        "sandbox_memory_mb" => Some("Maximum memory (MiB)"),
        "sandbox_scratch_mb" => Some("Maximum scratch disk (MiB)"),
        "credentials_aws" => Some("Allow AWS credentials"),
        "credentials_gcloud" => Some("Allow Google Cloud credentials"),
        "credentials_kubernetes" => Some("Allow Kubernetes credentials"),
        "read_only_roots" => Some("Read-only mounts"),
        "writable_roots" => Some("Writable project roots"),
        "shell_environment" => Some("Shell environment"),
        "shell_home" => Some("Shell home"),
        "sandbox_scan_limit" => Some("Secret scan limit"),
        "interface.colors" => Some("Colors"),
        "interface.composer_mode" => Some("Composer mode"),
        "interface.composer_line_numbers" => Some("Composer line numbers"),
        "interface.theme" => Some("Theme"),
        "interface.tool_details" => Some("Tool details"),
        "interface.footer_details" => Some("Footer details"),
        "interface.status_preset" => Some("Status line preset"),
        "interface.status_segments" => Some("Status line segments"),
        _ => None,
    };
    known.map(str::to_string).unwrap_or_else(|| {
        let mut text = key.replace(['.', '_'], " ");
        if let Some(first) = text.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        text
    })
}

pub fn max_length(key: &str) -> usize {
    match key {
        "api_proxy.provider_model" | "pinned_model" => 512,
        "api_proxy.port" => 5,
        "api_proxy.max_body_bytes" => 8,
        "model" => 256,
        "fallback" => 512,
        "provider" => 32,
        "backend" => 16,
        "mode" => 8,
        "permission_mode" => 16,
        "interface.theme" | "interface.status_preset" | "interface.composer_mode" => 16,
        "interface.status_segments" => 192,
        "read_only_roots" => 4096,
        "writable_roots" => 4096,
        "shell_environment" | "shell_home" => 4096,
        // Numeric bounds: 100 is three digits; one million is seven.
        "compact_threshold_percent" => 3,
        "compact_reserve_tokens" | "compact_after_tokens" => 7,
        "session_retention_days" => 3,
        "sandbox_cpu_cores" => 3,
        "sandbox_memory_mb" => 7,
        "sandbox_scratch_mb" => 8,
        "archived_tool_limit_kb" => 4,
        "git.name" => 256,
        "git.email" => 254,
        "quota" => 96,
        _ => 128,
    }
}

pub fn order(key: &str) -> u32 {
    CONFIG_KEYS
        .iter()
        .chain(INTERFACE_KEYS.iter())
        .position(|candidate| *candidate == key)
        .map(|index| index as u32)
        .unwrap_or(900)
}

/// The absolute compaction threshold that a fresh configuration uses.
/// `spore-harness` re-exports this constant from `config`.
pub const DEFAULT_COMPACT_AFTER_TOKENS: usize = 0;

pub fn default_value(key: &str) -> Value {
    if crate::api_proxy::KEYS.contains(&key) {
        return crate::api_proxy::default_value(key);
    }
    match key {
        "agent_backend" => Value::String("spore-regular".into()),
        "pinned_model" => Value::String("auto".into()),
        "interface.colors" | "interface.footer_details" => Value::Bool(true),
        "interface.composer_line_numbers" | "interface.tool_details" | "auto_resume" | "adhd" => {
            Value::Bool(false)
        }
        "extensions.typst" | "extensions.ouro" | "sandbox_network" => Value::Bool(true),
        "web_network" => Value::Bool(true),
        "delegation_enabled" => Value::Bool(false),
        "sandbox_read_only_home" | "sandbox_ssh_agent" => Value::Bool(false),
        "sandbox_cpu_cores" | "sandbox_memory_mb" => Value::from(0),
        "sandbox_scratch_mb" => Value::from(DEFAULT_SANDBOX_SCRATCH_MB),
        "credentials_aws" | "credentials_gcloud" | "credentials_kubernetes" => Value::Bool(false),
        "provider_rotation" => Value::Bool(true),
        "auto_continue_on_quota" => Value::Bool(true),
        "job_budget_ms" => Value::from(0),
        "defer_optional_tools" => Value::Bool(true),
        "interface.composer_mode" => Value::String("default".into()),
        "interface.theme" => Value::String("dark".into()),
        "interface.status_preset" => Value::String("compact".into()),
        "interface.status_segments" => Value::Array(
            DEFAULT_STATUS_SEGMENTS
                .iter()
                .map(|segment| Value::String((*segment).into()))
                .collect(),
        ),
        "provider_retries" => Value::from(2),
        "quota" => Value::Object(serde_json::Map::new()),
        "max_subagents" => Value::from(2),
        "session_retention_days" => Value::from(DEFAULT_SESSION_RETENTION_DAYS),
        "archived_tool_limit_kb" => Value::from(DEFAULT_ARCHIVED_TOOL_LIMIT_KB),
        "compact_reserve_tokens" => Value::from(16_384),
        "compact_threshold_percent" => Value::from(80),
        "compact_after_tokens" => Value::from(DEFAULT_COMPACT_AFTER_TOKENS as u64),
        "compact_keep_recent_tokens" => Value::from(20_000),
        "compact_summary_tokens" => Value::from(16_384),
        "context_prune" => serde_json::json!({"enabled": true, "max_chars": 4_096}),
        "mode" => Value::String("act".into()),
        "backend" => Value::String("bubblewrap".into()),
        "provider" | "model" | "permission_mode" | "git.name" | "git.email" => Value::Null,
        "tools" => Value::Array(
            DEFAULT_TOOLS
                .iter()
                .map(|name| Value::String((*name).into()))
                .collect(),
        ),
        "modules" => Value::Array(Vec::new()),
        "read_only_roots" => Value::Array(Vec::new()),
        "writable_roots" => Value::Array(Vec::new()),
        _ => Value::Null,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    pub group: String,
    pub value: Value,
    pub saved: Option<Value>,
    pub source: String,
    pub scope: String,
    pub application: String,
    pub restriction: Option<String>,
    pub choices: Vec<Value>,
    /// Trusted explanatory text, not a grant or an authorization decision.
    #[serde(default)]
    pub confirmation: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub max_length: usize,
    #[serde(default)]
    pub order: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub entries: Vec<Setting>,
}

pub fn group(key: &str) -> &'static str {
    match key {
        k if k.starts_with("extensions.") => GROUP_EXTENSIONS,
        k if k.starts_with("skills.") => GROUPS[2],
        k if k.starts_with("api_proxy.") => GROUP_API_PROXY,
        k if STORAGE_KEYS.contains(&k) => GROUP_GENERAL,
        k if k.starts_with("git.") => GROUP_GENERAL,
        "workspace" | "state_dir" | "auto_resume" | "profile" => GROUP_GENERAL,
        "pinned_model" => GROUP_AUTH,
        k if DEFAULT_MODEL_KEYS.contains(&k) => GROUP_AUTH,
        "provider"
        | "fallback"
        | "provider_retries"
        | "provider_rotation"
        | "auto_continue_on_quota"
        | "reasoning_effort"
        | "model"
        | "roles"
        | "endpoint" => GROUP_AUTH,
        "backend"
        | "container_image"
        | "sandbox_network"
        | "sandbox_ssh_agent"
        | "sandbox_read_only_home"
        | "credentials_aws"
        | "credentials_gcloud"
        | "credentials_kubernetes"
        | "sandbox_cpu_cores"
        | "sandbox_memory_mb"
        | "sandbox_scan_limit"
        | "read_only_roots"
        | "writable_roots"
        | "shell_environment"
        | "shell_home" => GROUP_SANDBOX,
        // The permission lists bound the sandbox view, so they belong to it.
        k if k.starts_with("permissions.") => GROUP_SANDBOX,
        "mode"
        | "permission_mode"
        | "tools"
        | "delegation_enabled"
        | "max_subagents"
        | "prewalk"
        | "prewalk_into"
        | "advisor"
        | "modules"
        | "project_trust"
        | "post_edit_diagnostics"
        | "background_checks" => GROUP_AI,
        "compact_reserve_tokens"
        | "compact_threshold_percent"
        | "compact_after_tokens"
        | "compact_keep_recent_tokens"
        | "compact_summary_tokens" => GROUP_COMPACTION,
        "adhd"
        | "interface.colors"
        | "interface.theme"
        | "interface.tool_details"
        | "interface.footer_details"
        | "interface.status_preset"
        | "interface.status_segments" => GROUP_INTERFACE,
        k if k.starts_with("interface.") => GROUP_INTERFACE,
        _ => GROUP_AI,
    }
}

pub fn choices(key: &str) -> Vec<Value> {
    if key == "agent_backend" {
        return vec![
            Value::String("spore-slim".into()),
            Value::String("spore-regular".into()),
        ];
    }
    if key == "delegation_enabled" {
        return vec![Value::Bool(false), Value::Bool(true)];
    }
    if matches!(key, "sandbox_network" | "sandbox_ssh_agent" | "web_network") {
        return vec![Value::Bool(false), Value::Bool(true)];
    }
    if key == "max_subagents" {
        return (1..=8).map(Value::from).collect();
    }
    if key == "api_proxy.reasoning_level" {
        return crate::api_proxy::REASONING_CHOICES
            .iter()
            .map(|level| Value::String((*level).into()))
            .collect();
    }
    if key == "api_proxy.compatibility" {
        return crate::api_proxy::COMPATIBILITY_CHOICES
            .iter()
            .map(|choice| Value::String((*choice).into()))
            .collect();
    }
    if key == "reasoning_effort" {
        return vec![
            Value::Null,
            Value::String("none".into()),
            Value::String("minimal".into()),
            Value::String("low".into()),
            Value::String("medium".into()),
            Value::String("high".into()),
            Value::String("xhigh".into()),
            Value::String("max".into()),
        ];
    }
    if key == "permission_mode" {
        return vec![
            Value::Null,
            Value::String("strict".into()),
            Value::String("guarded".into()),
            Value::String("permissive".into()),
            Value::String("yolo".into()),
        ];
    }
    if key == "tools" {
        return TOOL_CHOICES
            .iter()
            .map(|choice| Value::String((*choice).into()))
            .collect();
    }
    if key == "interface.composer_mode" {
        return vec![Value::String("default".into()), Value::String("vim".into())];
    }
    if key == "interface.theme" {
        return THEME_CHOICES
            .iter()
            .map(|choice| Value::String((*choice).into()))
            .collect();
    }
    if key == "interface.status_preset" {
        return STATUS_PRESETS
            .iter()
            .map(|choice| Value::String((*choice).into()))
            .collect();
    }
    if key == "interface.status_segments" {
        // Edited as a comma-separated list, not a single-choice menu.
        return Vec::new();
    }
    if key == "read_only_roots" {
        // Free-form absolute paths, not a single-choice menu.
        return Vec::new();
    }
    let strings: &[&str] = match key {
        "provider" => &[
            "codex",
            "claude",
            "commandcode",
            "commandcode-sub",
            "openai",
            "openai-compatible",
            "anthropic",
            "opencode",
            "opencode-go",
        ],
        // The settings UI edits only the host-isolated backends. Configuration
        // files and launch flags may still select docker or podman.
        "backend" => &["bubblewrap", "none"],
        "mode" => &["ask", "act"],
        _ => &[],
    };
    if INTERFACE_KEYS.contains(&key) {
        return vec![Value::Bool(true), Value::Bool(false)];
    }
    strings.iter().map(|s| Value::String((*s).into())).collect()
}
