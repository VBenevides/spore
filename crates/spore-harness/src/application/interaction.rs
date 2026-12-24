use crate::{
    application::{
        AppError, Application, SESSION_LIST_PREFIX_BYTES, SESSION_LIST_TAIL_BYTES, catalog,
        complete_lines, context_manager, is_message, provider, read_session_prefix,
        read_session_tail, session_candidates, session_header, session_record,
    },
    config::Config,
};
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_models::{
    ModelError,
    auth::{
        AccountKind as StoredAccountKind, Credential, CredentialSnapshot, HealthState, resolve_key,
    },
    http::Kind,
    oauth::{Callback, DeviceAuthorization, DeviceFlow, DevicePoll, LoopbackCallback, OAuthFlow},
    quota::QuotaClient,
};
use spore_protocol::{
    AccountKind, AccountQuota, AccountStatus, AccountSummary, QuotaWindow, UsageAccount,
};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Restore the selected route from this journal, never from another session.
pub(super) fn session_config(config: &Config, records: &[Value]) -> Result<Config, AppError> {
    let mut next = config.clone();
    if next.script.is_some() {
        return Ok(next);
    }
    next.provider = None;
    next.model = None;
    next.pinned_model = None;
    next.reasoning_effort = None;
    next.default_model_override = true;
    for record in records {
        match record["type"].as_str() {
            Some("model") => {
                next.provider = serde_json::from_value(record["provider"].clone())
                    .map_err(|_| AppError::Config("invalid session provider".into()))?;
                next.model = serde_json::from_value(record["model"].clone())
                    .map_err(|_| AppError::Config("invalid session model".into()))?;
                next.reasoning_effort = serde_json::from_value(record["thinking"].clone())
                    .map_err(|_| AppError::Config("invalid session thinking level".into()))?;
                next.pinned_model = if record["pinned"].as_bool().unwrap_or(true) {
                    next.provider
                        .zip(next.model.as_ref())
                        .map(|(provider, model)| crate::roles::RoleRoute {
                            provider,
                            model: model.clone(),
                        })
                } else {
                    None
                };
                next.default_model_override = next.provider.is_none();
            }
            Some("mode") if !next.read_only_host => {
                next.mode = match record["mode"].as_str() {
                    Some("act") => spore_policy::Mode::Act,
                    Some("ask") => spore_policy::Mode::Ask,
                    _ => return Err(AppError::Config("invalid session mode".into())),
                };
            }
            Some("thinking") => {
                next.reasoning_effort = serde_json::from_value(record["effort"].clone())
                    .map_err(|_| AppError::Config("invalid session thinking level".into()))?;
            }
            _ => {}
        }
    }
    if next.provider != config.provider {
        next.endpoint = if next.provider == Some(Kind::OpenAiCompatible) {
            compatible_endpoint(config)
        } else {
            None
        };
    }
    if let Some(model) = &next.model {
        validate_model(model)?;
    }
    Ok(next)
}

/// An unpinned journal route came from default routing when it was recorded. If
/// no default slot names that route today, the user has edited the slots since
/// then, so the session moves to the first default route that can serve. A
/// pinned route, a script, and a list with no slots are left alone. Returns
/// whether the route changed, so the caller can record it in the journal.
pub(super) fn follow_default_routes(config: &mut Config) -> bool {
    if config.script.is_some() || config.pinned_model.is_some() {
        return false;
    }
    let Some(current) = config.provider else {
        return false;
    };
    let defaults = config.effective_default_models();
    let names_current = defaults
        .routes()
        .any(|(_, route)| route.provider == current && route.model == config.model_id());
    if names_current {
        return false;
    }
    let Some(route) = defaults
        .routes()
        .find(|(_, route)| super::route_available(route.provider, &config.state_dir))
        .or_else(|| defaults.routes().next())
        .map(|(_, route)| route.clone())
    else {
        return false;
    };
    if config.provider != Some(route.provider) {
        config.endpoint = if route.provider == Kind::OpenAiCompatible {
            compatible_endpoint(config)
        } else {
            None
        };
    }
    config.provider = Some(route.provider);
    config.model = Some(route.model);
    config.reasoning_effort = route.thinking;
    true
}

const DEVICE_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

fn route_kind(provider: &str) -> Option<Kind> {
    match provider {
        "codex" => Some(Kind::Codex),
        "claude" => Some(Kind::Claude),
        "opencode-go" => Some(Kind::OpenCodeGo),
        "commandcode" => Some(Kind::CommandCode),
        "commandcode-sub" => Some(Kind::CommandCodeSub),
        "openai-api" => Some(Kind::OpenAi),
        "openai-compatible" => Some(Kind::OpenAiCompatible),
        "anthropic-api" => Some(Kind::Anthropic),
        "opencode" => Some(Kind::OpenCode),
        _ => None,
    }
}

fn quota_error(error: &spore_models::quota::QuotaError) -> String {
    use spore_models::quota::QuotaError;
    match error {
        QuotaError::Http(429) => "rate limited".into(),
        QuotaError::Http(status) => format!("HTTP {status}"),
        QuotaError::Network => "network error".into(),
        QuotaError::Invalid => "invalid response".into(),
        QuotaError::Cancelled | QuotaError::Unavailable => "timed out".into(),
    }
}

fn protocol_quota(quota: spore_models::quota::AccountQuota) -> AccountQuota {
    let window = |window: spore_models::quota::QuotaWindow| QuotaWindow {
        remaining_percent: window.remaining_percent,
        resets_at: window.resets_at,
    };
    AccountQuota {
        five_hour: quota.five_hour.map(window),
        weekly: quota.weekly.map(window),
        monthly: quota.monthly.map(window),
    }
}

pub(super) struct PendingDevice {
    flow: DeviceFlow,
    authorization: DeviceAuthorization,
}
pub(super) struct PendingLogin {
    kind: Kind,
    flow: Option<OAuthFlow>,
    callback: Option<LoopbackCallback>,
    device: Option<PendingDevice>,
    compatible_endpoint: Option<String>,
    started: Instant,
}

fn billing_label(kind: Kind, credentials: &CredentialSnapshot) -> &'static str {
    if kind == Kind::OpenCodeGo
        && credentials
            .active(kind.credential_id(), spore_models::auth::now())
            .is_some_and(|account| matches!(account.credential, Credential::OAuth { .. }))
    {
        return "Go subscription (OAuth)";
    }
    kind.billing_label()
}
/// One `/model` row before it becomes protocol JSON. Static catalog metadata is
/// authoritative; discovery and custom rows carry only what is known.
struct ModelRow {
    provider: &'static str,
    id: String,
    name: String,
    context_tokens: Option<usize>,
    output_tokens: Option<usize>,
    reasoning_efforts: Vec<String>,
    known: bool,
    project: bool,
    billing: String,
}

impl ModelRow {
    fn from_catalog(
        kind: Kind,
        model: &spore_models::catalog::CatalogModel,
        billing: String,
    ) -> Self {
        Self {
            provider: route_name(kind),
            id: model.id.clone(),
            name: model.name.clone(),
            context_tokens: Some(model.context_tokens),
            output_tokens: Some(model.output_tokens),
            reasoning_efforts: spore_models::catalog::reasoning_levels(model)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            known: true,
            project: false,
            billing,
        }
    }

    fn from_discovery(
        kind: Kind,
        model: &spore_models::discovery::RemoteModel,
        billing: String,
    ) -> Self {
        Self {
            provider: route_name(kind),
            id: model.id.clone(),
            name: humanize_model_id(&model.id),
            context_tokens: model.context_tokens,
            output_tokens: model.output_tokens,
            reasoning_efforts: model.reasoning_efforts.clone().unwrap_or_default(),
            // A list that only names the model says nothing about reasoning,
            // so "none" would claim more than the list shows.
            known: model.context_tokens.is_some()
                || model.output_tokens.is_some()
                || model.reasoning_efforts.is_some(),
            project: false,
            billing,
        }
    }

    fn custom(kind: Kind, model: String, billing: String) -> Self {
        Self {
            provider: route_name(kind),
            id: model.clone(),
            name: model,
            context_tokens: None,
            output_tokens: None,
            reasoning_efforts: Vec::new(),
            known: false,
            project: true,
            billing,
        }
    }

    fn current(kind: Kind, id: &str, billing: String) -> Self {
        if let Some(model) = spore_models::catalog::find(kind, id) {
            return Self::from_catalog(kind, model, billing);
        }
        Self {
            provider: route_name(kind),
            id: id.into(),
            name: id.into(),
            context_tokens: None,
            output_tokens: None,
            reasoning_efforts: Vec::new(),
            known: false,
            project: false,
            billing,
        }
    }

    fn label(&self) -> String {
        let reasoning = if !self.known {
            "unknown".to_owned()
        } else if self.reasoning_efforts.is_empty() {
            "none".to_owned()
        } else {
            self.reasoning_efforts.join(",")
        };
        let project = if self.project { " · project" } else { "" };
        format!(
            "{} · {} ({}) · ctx {} / out {} · reasoning: {reasoning}{project} · {}",
            self.provider,
            self.name,
            self.id,
            token_label(self.context_tokens),
            token_label(self.output_tokens),
            self.billing
        )
    }

    fn json(&self, current: bool) -> Value {
        json!({
            "provider": self.provider,
            "id": self.id,
            "name": self.name,
            "context_tokens": self.context_tokens,
            "output_tokens": self.output_tokens,
            "reasoning_efforts": self.reasoning_efforts,
            "label": self.label(),
            "current": current,
            "catalog": self.project,
        })
    }
}

fn token_label(tokens: Option<usize>) -> String {
    tokens.map_or_else(|| "?".into(), format_token_count)
}

fn format_token_count(tokens: usize) -> String {
    if tokens >= 1_000_000 {
        let value = format!("{:.2}", tokens as f64 / 1_000_000.0);
        format!("{}M", value.trim_end_matches('0').trim_end_matches('.'))
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn humanize_model_id(id: &str) -> String {
    const ACRONYMS: [&str; 6] = ["ai", "api", "glm", "gpt", "llm", "mcp"];
    id.split(['-', '_', '.'])
        .filter(|token| !token.is_empty())
        .map(|token| {
            if ACRONYMS
                .iter()
                .any(|acronym| token.eq_ignore_ascii_case(acronym))
            {
                token.to_ascii_uppercase()
            } else {
                let mut chars = token.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_uppercase().collect::<String>() + chars.as_str()
                })
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn contains_model(rows: &[ModelRow], provider: &str, id: &str) -> bool {
    rows.iter()
        .any(|row| row.provider == provider && row.id == id)
}

/// Resolve only an explicitly configured compatible endpoint. Never reuse a
/// different provider's endpoint or send its credentials to this route.
pub(super) fn compatible_endpoint(config: &Config) -> Option<String> {
    if config.provider == Some(Kind::OpenAiCompatible) && config.endpoint.is_some() {
        return config.endpoint.clone();
    }
    let saved = Config::load(&crate::state::config_path(&config.state_dir)).ok()?;
    (saved.provider == Some(Kind::OpenAiCompatible))
        .then_some(saved.endpoint)
        .flatten()
}

/// Live discovery fills identities the bundled catalog does not know. A
/// configured OpenCode Go account still has a selectable default even when
/// discovery fails and the route publishes no other entry.
fn add_discovered_models(
    config: &Config,
    credentials: &CredentialSnapshot,
    discovery: &mut crate::model_discovery::Cache,
    models: &mut Vec<ModelRow>,
) {
    let mut go_discovered = false;
    let mut go_fallback = false;
    let compatible_endpoint = compatible_endpoint(config);
    for kind in [
        Kind::OpenAi,
        Kind::OpenAiCompatible,
        Kind::Anthropic,
        Kind::OpenCode,
        Kind::OpenCodeGo,
    ] {
        let environment = std::env::var(kind.api_key_variable()).ok();
        if kind == Kind::OpenAiCompatible && compatible_endpoint.is_none() {
            continue;
        }
        if kind != Kind::OpenAiCompatible
            && !crate::model_discovery::configured_with(
                kind,
                Some(credentials),
                environment.as_deref(),
            )
        {
            continue;
        }
        let billing = billing_label(kind, credentials).to_owned();
        match crate::model_discovery::list_blocking_with_credentials(
            kind,
            &config.state_dir,
            Some(credentials),
            environment,
            if kind == Kind::OpenAiCompatible {
                compatible_endpoint.as_deref()
            } else if config.provider == Some(Kind::OpenAiCompatible) {
                None
            } else {
                config.endpoint.as_deref()
            },
            discovery,
        ) {
            Ok(report) if !report.models.is_empty() => {
                go_discovered |= kind == Kind::OpenCodeGo;
                for model in report.models {
                    if !contains_model(models, route_name(kind), &model.id) {
                        models.push(ModelRow::from_discovery(kind, &model, billing.clone()));
                    }
                }
            }
            _ if kind == Kind::OpenCodeGo => go_fallback = true,
            _ => {}
        }
    }
    if go_fallback
        && !go_discovered
        && !models
            .iter()
            .any(|model| model.provider == route_name(Kind::OpenCodeGo))
    {
        let mut defaults = config.clone();
        defaults.provider = Some(Kind::OpenCodeGo);
        defaults.model = None;
        let id = defaults.model_id().to_owned();
        let billing = billing_label(Kind::OpenCodeGo, credentials).to_owned();
        models.push(ModelRow::current(Kind::OpenCodeGo, &id, billing));
    }
}

/// Whether each route has a stored account or an environment API key.
fn configured_routes(
    config: &Config,
    credentials: &CredentialSnapshot,
) -> std::collections::BTreeMap<&'static str, bool> {
    let compatible_endpoint = compatible_endpoint(config);
    let mut configured = std::collections::BTreeMap::new();
    for kind in [
        Kind::Codex,
        Kind::Claude,
        Kind::CommandCode,
        Kind::CommandCodeSub,
        Kind::OpenAi,
        Kind::OpenAiCompatible,
        Kind::Anthropic,
        Kind::OpenCode,
        Kind::OpenCodeGo,
    ] {
        let stored = !credentials.accounts(kind.credential_id()).is_empty();
        let from_env =
            std::env::var(kind.api_key_variable()).is_ok_and(|value| !value.trim().is_empty());
        let endpoint_ready = kind == Kind::OpenAiCompatible && compatible_endpoint.is_some();
        configured.insert(route_name(kind), stored || from_env || endpoint_ready);
    }
    configured
}

/// Where a Command Code subscriber creates or copies a Provider API key.
pub const COMMANDCODE_STUDIO_URL: &str = "https://commandcode.ai/studio";
pub(super) fn route(name: &str) -> Result<Kind, AppError> {
    match name {
        "codex" => Ok(Kind::Codex),
        "claude" => Ok(Kind::Claude),
        "openai" | "open_ai" => Ok(Kind::OpenAi),
        "openai-compatible" => Ok(Kind::OpenAiCompatible),
        "anthropic" => Ok(Kind::Anthropic),
        "opencode" => Ok(Kind::OpenCode),
        "opencode-go" | "opencode_go" => Ok(Kind::OpenCodeGo),
        "commandcode" => Ok(Kind::CommandCode),
        "commandcode-sub" | "commandcode_sub" => Ok(Kind::CommandCodeSub),
        _ => Err(AppError::Config(
            "unknown provider; use codex, claude, commandcode, commandcode-sub, openai, openai-compatible, anthropic, opencode, or opencode-go"
                .into(),
        )),
    }
}
pub(super) fn route_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Codex => "codex",
        Kind::Claude => "claude",
        Kind::OpenAi => "openai",
        Kind::OpenAiCompatible => "openai-compatible",
        Kind::Anthropic => "anthropic",
        Kind::OpenCode => "opencode",
        Kind::OpenCodeGo => "opencode-go",
        Kind::CommandCode => "commandcode",
        Kind::CommandCodeSub => "commandcode-sub",
    }
}
pub(super) fn validate_model(model: &str) -> Result<(), AppError> {
    if model.is_empty()
        || model.len() > 256
        || model.chars().any(char::is_whitespace)
        || model.chars().any(char::is_control)
    {
        return Err(AppError::Config("invalid model identifier".into()));
    }
    Ok(())
}
impl Application {
    pub fn list_models(&self) -> Result<Vec<Value>, AppError> {
        Self::list_models_at(&self.config, &self.model.id)
    }

    fn add_saved_models(
        credentials: &CredentialSnapshot,
        models: &mut Vec<ModelRow>,
        saved: Vec<(Kind, String)>,
    ) {
        for (kind, model) in saved {
            if !contains_model(models, route_name(kind), &model) {
                let billing = billing_label(kind, credentials).to_owned();
                models.push(ModelRow::custom(kind, model, billing));
            }
        }
    }

    fn model_values(
        config: &Config,
        credentials: &CredentialSnapshot,
        current_model: &str,
        models: &[ModelRow],
    ) -> Vec<Value> {
        let current_provider = config.selected_provider().map(route_name);
        let mut values = models
            .iter()
            .map(|model| {
                model.json(current_provider == Some(model.provider) && model.id == current_model)
            })
            .collect::<Vec<_>>();
        let configured = configured_routes(config, credentials);
        for (value, model) in values.iter_mut().zip(models.iter()) {
            value["configured"] = json!(configured.get(model.provider).copied().unwrap_or(false));
        }
        // Keep the current route. With no configured route, keep every row.
        if configured.values().any(|ready| *ready) {
            values.retain(|model| model["configured"] == true || model["current"] == true);
        }
        if let Some(index) = values.iter().position(|model| model["current"] == true) {
            let current = values.remove(index);
            values.insert(0, current);
        }
        values
    }

    /// List models from a read-only configuration while a turn owns the application.
    pub fn list_models_at(config: &Config, current_model: &str) -> Result<Vec<Value>, AppError> {
        if config.script.is_some() {
            return Ok(vec![json!({
                "provider": "scripted",
                "id": current_model,
                "name": "Scripted",
                "context_tokens": null,
                "output_tokens": null,
                "reasoning_efforts": [],
                "label": "Scripted · offline fixture",
                "current": true,
            })]);
        }
        let credentials = crate::state::credential_store(&config.state_dir)
            .snapshot()
            .unwrap_or_default();
        let mut discovery = crate::model_discovery::load(&config.state_dir);
        let mut models = Vec::new();
        for kind in [
            Kind::Codex,
            Kind::Claude,
            Kind::CommandCode,
            Kind::CommandCodeSub,
            Kind::OpenAi,
            Kind::Anthropic,
            Kind::OpenCode,
            Kind::OpenCodeGo,
        ] {
            let billing = billing_label(kind, &credentials).to_owned();
            for model in spore_models::catalog::all()
                .into_iter()
                .filter(|model| model.provider == kind)
            {
                models.push(ModelRow::from_catalog(kind, model, billing.clone()));
            }
        }
        Self::add_saved_models(
            &credentials,
            &mut models,
            catalog::read_workspace(&config.workspace)?,
        );
        Self::add_saved_models(
            &credentials,
            &mut models,
            catalog::read_legacy(&config.state_dir)?,
        );
        add_discovered_models(config, &credentials, &mut discovery, &mut models);
        if let Some(kind) = config.selected_provider()
            && !contains_model(&models, route_name(kind), current_model)
        {
            let billing = billing_label(kind, &credentials).to_owned();
            models.push(ModelRow::current(kind, current_model, billing));
        }
        Ok(Self::model_values(
            config,
            &credentials,
            current_model,
            &models,
        ))
    }
    /// Sanitized account list. It never exposes credential material.
    pub fn list_accounts(&self, provider: Option<&str>) -> Result<Vec<AccountSummary>, AppError> {
        Self::list_accounts_at(&self.config.state_dir, provider)
    }

    /// Read account metadata without borrowing the active application.
    pub fn list_accounts_at(
        state_dir: &std::path::Path,
        provider: Option<&str>,
    ) -> Result<Vec<AccountSummary>, AppError> {
        let store = crate::state::credential_store(state_dir);
        let groups = match provider {
            Some(provider) => {
                let summaries = store.summaries(provider)?;
                if summaries.is_empty() {
                    std::collections::BTreeMap::new()
                } else {
                    std::collections::BTreeMap::from([(provider.to_owned(), summaries)])
                }
            }
            None => store.summaries_all()?,
        };
        let now = spore_models::auth::now();
        let mut accounts = Vec::new();
        for (provider, summaries) in groups {
            let active = store.active(&provider, now)?.map(|account| account.id);
            accounts.extend(summaries.into_iter().map(|summary| AccountSummary {
                provider: provider.clone(),
                active: active.as_deref() == Some(summary.id.as_str()),
                account_id: summary.id,
                label: summary.label,
                kind: match summary.kind {
                    StoredAccountKind::OAuth => AccountKind::OAuth,
                    StoredAccountKind::ApiKey => AccountKind::ApiKey,
                },
                status: match summary.state {
                    HealthState::Ok => AccountStatus::Ok,
                    HealthState::Quota => AccountStatus::Quota,
                    HealthState::Error => AccountStatus::Error,
                },
                remaining_percent: summary.remaining_percent,
                cooldown_until: summary.cooldown_until,
                expires_at: summary.expires_at,
                last_used_at: (summary.last_used_at > 0).then_some(summary.last_used_at),
            }));
        }
        Ok(accounts)
    }
    /// Refresh an expired subscription credential before a monitoring read.
    /// A model call refreshes on use, so the dashboard must do the same or
    /// every read fails and the row shows no quota windows. A failed refresh
    /// keeps the stored credential.
    async fn refreshed_credential(
        store: &spore_models::auth::CredentialStore,
        kind: Kind,
        account: &str,
        credential: Credential,
        cancel: CancellationToken,
    ) -> Credential {
        let expired = matches!(
            &credential,
            Credential::OAuth { expires_at, .. } if *expires_at <= spore_models::auth::now()
        );
        if !expired {
            return credential;
        }
        match crate::model_discovery::refresh_account(store, kind, account, cancel).await {
            Ok(refreshed) => refreshed,
            Err(_) => credential,
        }
    }
    /// All-account dashboard rows with quota windows and local interaction
    /// history. Quota fetching is bounded and failures degrade to empty
    /// windows; local history is read from the bounded state file.
    pub async fn account_usage(&self) -> Result<Vec<UsageAccount>, AppError> {
        Self::account_usage_at(&self.config.state_dir).await
    }

    /// Fetch the quota of every account within a bounded deadline. A failure
    /// or a timeout becomes an error text for that account.
    async fn fetch_quotas<'a>(
        store: &spore_models::auth::CredentialStore,
        providers: impl Iterator<Item = &'a String>,
    ) -> Result<
        (
            std::collections::BTreeMap<(String, String), AccountQuota>,
            std::collections::HashMap<(String, String), String>,
        ),
        AppError,
    > {
        let mut quotas = std::collections::BTreeMap::new();
        let mut errors = std::collections::HashMap::new();
        let mut jobs = Vec::new();
        for provider in providers {
            let Some(kind) = route_kind(provider) else {
                continue;
            };
            for account in store.accounts(provider)? {
                jobs.push((
                    provider.clone(),
                    kind,
                    account.id.clone(),
                    account.credential.clone(),
                ));
            }
        }
        if jobs.is_empty() {
            return Ok((quotas, errors));
        }
        let client = QuotaClient::new();
        let cancel = CancellationToken::new();
        let mut set = tokio::task::JoinSet::new();
        for (provider, kind, account, credential) in jobs {
            let client = client.clone();
            let cancel = cancel.clone();
            let labeled = store.accounts(&provider)?.iter().any(|stored| {
                stored.id == account && (stored.label.is_some() || credential.email().is_some())
            });
            let store = store.clone();
            set.spawn(async move {
                // An expired token returns no quota, and the account row then
                // looks unsupported. Refresh it the way a model call would.
                let credential =
                    Self::refreshed_credential(&store, kind, &account, credential, cancel.clone())
                        .await;
                if !labeled
                    && let Some(email) = client
                        .profile_email(kind, &credential, cancel.clone())
                        .await
                {
                    let _ = store.label_if_empty(&provider, &account, &email);
                }
                let quota = client.fetch(kind, &credential, cancel).await;
                (provider, account, quota)
            });
        }
        let deadline = tokio::time::sleep(Duration::from_secs(7));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                joined = set.join_next() => {
                    let Some(joined) = joined else { break };
                    let Ok((provider, account, quota)) = joined else { continue };
                    match quota {
                        Ok(quota) => {
                            quotas.insert((provider, account), protocol_quota(quota));
                        }
                        Err(error) => {
                            errors.insert((provider, account), quota_error(&error));
                        }
                    }
                }
                _ = &mut deadline => {
                    cancel.cancel();
                    set.abort_all();
                    while let Some(Ok((provider, account, _))) = set.join_next().await {
                        errors.insert((provider, account), "timed out".into());
                    }
                    break;
                }
            }
        }
        Ok((quotas, errors))
    }

    fn record_account_quota(
        store: &spore_models::auth::CredentialStore,
        provider: &str,
        account: &str,
        quota: AccountQuota,
        now: u64,
    ) {
        if let Some(remaining) = [quota.five_hour, quota.weekly, quota.monthly]
            .into_iter()
            .flatten()
            .map(|window| window.remaining_percent)
            .min()
        {
            // An exhausted window blocks this route until its reset.
            let reset_at = [quota.five_hour, quota.weekly, quota.monthly]
                .into_iter()
                .flatten()
                .filter(|window| window.remaining_percent == 0)
                .map(|window| window.resets_at)
                .filter(|resets_at| *resets_at > now)
                .max()
                .unwrap_or(0);
            let _ = store.record_remaining(provider, account, remaining, reset_at, now);
        }
        if let Some(window) = quota.five_hour {
            let _ = store.record_five_hour(provider, account, window.remaining_percent, now);
        }
    }

    /// Fetch monitoring data without borrowing the application owned by a turn.
    pub async fn account_usage_at(
        state_dir: &std::path::Path,
    ) -> Result<Vec<UsageAccount>, AppError> {
        let store = crate::state::credential_store(state_dir);
        let groups = store.summaries_all()?;
        let now = spore_models::auth::now();
        let history = crate::usage_history::UsageHistory::new(state_dir);
        let local = history.summaries(now);
        let (quotas, errors) = Self::fetch_quotas(&store, groups.keys()).await?;
        // The lookup can take seconds. Read the accounts again, so that a
        // logout or a selection during the wait is shown.
        let groups = store.summaries_all()?;
        let mut accounts = Vec::new();
        for (provider, summaries) in groups {
            let active = store.active(&provider, now)?.map(|account| account.id);
            for summary in summaries {
                let local_usage = local
                    .get(&(provider.clone(), Some(summary.id.clone())))
                    .copied()
                    .unwrap_or_default();
                let quota = quotas
                    .get(&(provider.clone(), summary.id.clone()))
                    .copied()
                    .unwrap_or_default();
                // A provider-reported exhausted window is a quota state even
                // when no 429 has been observed in this client yet.
                let stored_status = match summary.state {
                    HealthState::Ok => AccountStatus::Ok,
                    HealthState::Quota => AccountStatus::Quota,
                    HealthState::Error => AccountStatus::Error,
                };
                // Feed fresh provider quota back to account selection so a nearly
                // exhausted account yields to another account of the same provider.
                Self::record_account_quota(&store, &provider, &summary.id, quota, now);
                let status = if stored_status == AccountStatus::Ok
                    && [quota.five_hour, quota.weekly, quota.monthly]
                        .into_iter()
                        .flatten()
                        .any(|window| window.remaining_percent == 0)
                {
                    AccountStatus::Quota
                } else {
                    stored_status
                };
                let quota_error = errors.get(&(provider.clone(), summary.id.clone())).cloned();
                accounts.push(UsageAccount {
                    provider: provider.clone(),
                    active: active.as_deref() == Some(summary.id.as_str()),
                    account_id: summary.id,
                    label: summary.label,
                    kind: match summary.kind {
                        StoredAccountKind::OAuth => AccountKind::OAuth,
                        StoredAccountKind::ApiKey => AccountKind::ApiKey,
                    },
                    status,
                    cooldown_until: summary.cooldown_until,
                    expires_at: summary.expires_at,
                    last_used_at: (summary.last_used_at > 0).then_some(summary.last_used_at),
                    quota,
                    quota_error,
                    local: local_usage,
                });
            }
        }
        Ok(accounts)
    }
    /// Select one stored account as the active credential for its provider.
    pub fn select_account(&self, provider: &str, account_id: &str) -> Result<(), AppError> {
        let store = crate::state::credential_store(&self.config.state_dir);
        store.select(provider, Some(account_id))?;
        Ok(())
    }
    /// Move one stored account up or down the provider priority order.
    pub fn move_account(
        &self,
        provider: &str,
        account_id: &str,
        delta: i8,
    ) -> Result<(), AppError> {
        let store = crate::state::credential_store(&self.config.state_dir);
        store.move_account(provider, account_id, delta)?;
        Ok(())
    }
    /// Remove exactly one account. Unknown identities fail closed.
    pub fn remove_account(&self, provider: &str, account_id: &str) -> Result<(), AppError> {
        let store = crate::state::credential_store(&self.config.state_dir);
        if !store.remove_account(provider, account_id)? {
            return Err(AppError::Config("account does not exist".into()));
        }
        Ok(())
    }
    pub fn add_model(&mut self, name: &str, model: &str) -> Result<Vec<Value>, AppError> {
        self.add_model_entry(name, model)?;
        self.list_models()
    }
    /// The model that a listing marks as current.
    pub fn current_model_id(&self) -> &str {
        &self.model.id
    }
    /// Save the pair without listing models, which can wait for providers.
    pub fn add_model_entry(&mut self, name: &str, model: &str) -> Result<(), AppError> {
        if self.config.script.is_some() {
            return Err(AppError::Config(
                "Scripted sessions cannot add live models.".into(),
            ));
        }
        validate_model(model)?;
        let kind = route(name)?;
        // Validate the legacy merge source before writing, so a corrupt old
        // catalog cannot turn a successful workspace write into a late error.
        catalog::read_legacy(&self.config.state_dir)?;
        catalog::add(&self.config.workspace, kind, model)?;
        Ok(())
    }
    /// Remove one explicitly added pair. A discovered model is refused, because
    /// only the workspace catalog stores explicit additions.
    pub fn remove_model(&mut self, name: &str, model: &str) -> Result<Vec<Value>, AppError> {
        self.remove_model_entry(name, model)?;
        self.list_models()
    }
    /// Remove the pair without listing models.
    pub fn remove_model_entry(&mut self, name: &str, model: &str) -> Result<(), AppError> {
        if self.config.script.is_some() {
            return Err(AppError::Config(
                "Scripted sessions cannot remove live models.".into(),
            ));
        }
        validate_model(model)?;
        let kind = route(name)?;
        catalog::remove(&self.config.workspace, kind, model)?;
        Ok(())
    }
    /// Levels for display, from the same provider contract used to send
    /// requests. Never waits for the network.
    pub fn reasoning_levels(&self) -> Vec<spore_models::ReasoningEffort> {
        self.levels(crate::reasoning::cached_reasoning_levels_for_endpoint)
    }

    fn levels(
        &self,
        compatible: fn(
            Kind,
            &std::path::Path,
            &str,
            Option<&str>,
        ) -> Vec<spore_models::ReasoningEffort>,
    ) -> Vec<spore_models::ReasoningEffort> {
        if self.config.script.is_some() {
            return Vec::new();
        }
        let Some((kind, model)) = self.active_route() else {
            return Vec::new();
        };
        if kind == Kind::OpenAiCompatible {
            let endpoint = (self.config.provider == Some(kind))
                .then_some(self.config.endpoint.as_deref())
                .flatten();
            return compatible(kind, &self.config.state_dir, &model, endpoint);
        }
        if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo)
            && let Some(plan) =
                crate::model_discovery::reasoning_plan(&kind, &self.config.state_dir, &model)
        {
            return plan.supported;
        }
        // Transport style does not change the catalog's supported effort ladder.
        spore_models::catalog::find(kind, &model)
            .and_then(|model| spore_models::ReasoningPlan::from_catalog(kind, model, false))
            .map_or_else(Vec::new, |plan| plan.supported)
    }

    /// The route the next request uses. An unselected provider takes its route
    /// from the launch defaults, so the thinking ladder must read that route.
    fn active_route(&self) -> Option<(Kind, String)> {
        if let Some(kind) = self.config.provider {
            return Some((kind, self.config.model_id().to_owned()));
        }
        let defaults = self
            .config
            .default_models
            .as_ref()
            .or(self.config.launch_default_models.as_ref())?;
        let route = defaults.primary.as_ref()?;
        Some((route.provider, route.model.clone()))
    }

    pub fn set_thinking(&mut self, effort: Option<String>) -> Result<(), AppError> {
        if let Some(pool) = &self.delegation {
            pool.ensure_idle()?;
        }
        if self.config.script.is_some() {
            return Err(AppError::Config(
                "scripted sessions cannot change thinking levels".into(),
            ));
        }
        let effort = effort
            .map(|value| serde_json::from_value(json!(value)))
            .transpose()
            .map_err(|error| AppError::Config(format!("invalid thinking level: {error}")))?;
        if let Some(effort) = effort
            && !self
                .levels(crate::reasoning::reasoning_levels_for_endpoint)
                .contains(&effort)
        {
            return Err(AppError::Config(
                "thinking level is unsupported for this model".into(),
            ));
        }
        let mut config = self.config.clone();
        config.reasoning_effort = effort;
        if let Some(kind) = config.provider {
            let model = config.model_id().to_owned();
            if let Some(route) = config
                .default_models
                .as_mut()
                .and_then(|defaults| defaults.route_mut(kind, &model))
            {
                route.thinking = effort;
            }
        }
        if config.default_models.is_none()
            && let Some(defaults) = config.launch_default_models.as_mut()
        {
            for route in [&mut defaults.primary, &mut defaults.secondary]
                .into_iter()
                .flatten()
            {
                route.thinking = effort;
            }
        }
        config.resolve_reasoning();
        // Build and validate before changing any live state.
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        let context = context_manager(provider.clone(), &config);
        self.session
            .append(json!({"type":"thinking","effort":effort}))?;
        self.model = provider.model();
        if let Some(pool) = &self.delegation {
            pool.set_provider(provider.clone());
        }
        self.agent.set_provider(provider, context.clone());
        self.context = context;
        self.config = config;
        self.fallback_used = fallback_used;
        self.fallback_routes = fallback_routes;
        Ok(())
    }

    pub fn select_model(&mut self, name: &str, model: &str) -> Result<(), AppError> {
        self.select_model_with_thinking(name, model, self.config.reasoning_effort, true)
    }

    pub(super) fn select_default_route(
        &mut self,
        route: &crate::default_models::DefaultModel,
    ) -> Result<(), AppError> {
        self.select_model_with_thinking(
            route_name(route.provider),
            &route.model,
            route.thinking,
            false,
        )
    }

    /// Apply a settings pin through the same provider switch as model selection.
    /// Clearing a pin keeps the current route until default routing refreshes it.
    pub fn set_session_pin(
        &mut self,
        pinned: Option<crate::roles::RoleRoute>,
    ) -> Result<(), AppError> {
        if self.config.pinned_model == pinned
            && pinned.as_ref().is_none_or(|route| {
                self.config.provider == Some(route.provider)
                    && self.config.model_id() == route.model
            })
        {
            return Ok(());
        }
        if let Some(route) = pinned {
            return self.select_model(route_name(route.provider), &route.model);
        }
        self.config.pinned_model = None;
        self.session.append(json!({
            "type": "model",
            "provider": self.config.provider,
            "model": self.config.model_id(),
            "thinking": self.config.reasoning_effort,
            "pinned": self.config.pinned_model.is_some(),
        }))?;
        Ok(())
    }

    /// After settings clear the pin, serve the next turn from the first
    /// default route that has credentials and quota.
    pub fn refresh_route_after_unpin(&mut self) -> Result<(), AppError> {
        if self.config.script.is_some() || self.config.pinned_model.is_some() {
            return Ok(());
        }
        let defaults = self.config.effective_default_models();
        let route = defaults
            .routes()
            .map(|(_, route)| route)
            .find(|route| super::route_available(route.provider, &self.config.state_dir))
            .cloned();
        let Some(route) = route else {
            return Ok(());
        };
        if self.config.provider == Some(route.provider) && self.config.model_id() == route.model {
            return Ok(());
        }
        self.select_default_route(&route)
    }

    fn select_model_with_thinking(
        &mut self,
        name: &str,
        model: &str,
        thinking: Option<spore_models::ReasoningEffort>,
        pin_session: bool,
    ) -> Result<(), AppError> {
        if let Some(pool) = &self.delegation {
            pool.ensure_idle()?;
        }
        if self.config.script.is_some() {
            return if name == "scripted" && model == self.model.id {
                Ok(())
            } else {
                Err(AppError::Config(
                    "scripted sessions cannot select live providers".into(),
                ))
            };
        }
        validate_model(model)?;
        let mut config = self.config.clone();
        let kind = route(name)?;
        if Some(kind) != config.provider {
            config.endpoint = if kind == Kind::OpenAiCompatible {
                compatible_endpoint(&config)
            } else {
                None
            };
        }
        config.provider = Some(kind);
        config.model = Some(model.into());
        if pin_session {
            config.pinned_model = Some(crate::roles::RoleRoute {
                provider: kind,
                model: model.into(),
            });
        }
        config.reasoning_effort = thinking;
        config.resolve_reasoning();
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        let context = context_manager(provider.clone(), &config);
        self.session.append(json!({"type":"model","provider":kind,"model":model,"thinking":config.reasoning_effort,"pinned":config.pinned_model.is_some()}))?;
        self.model = provider.model();
        if let Some(pool) = &self.delegation {
            pool.set_provider(provider.clone());
        }
        self.agent.set_provider(provider, context.clone());
        self.context = context;
        self.config = config;
        self.fallback_used = fallback_used;
        self.fallback_routes = fallback_routes;
        Ok(())
    }
    /// Read only bounded session prefixes, without taking their writer locks.
    /// Invalid, unreadable, non-private, and symlinked files are skipped so one
    /// bad journal never hides the rest of the current workspace.
    pub fn list_sessions(&self) -> Result<Vec<Value>, AppError> {
        list_sessions_at(&self.config, &self.session_id)
    }
    /// Whether `begin_login` waits for a remote server for this provider.
    pub fn login_starts_remotely(name: &str) -> bool {
        route(name).is_ok_and(Kind::supports_device_login)
    }

    pub async fn begin_login(&mut self, name: &str) -> Result<Value, AppError> {
        let kind = route(name)?;
        if kind.supports_device_login() {
            return self
                .begin_device_login(kind, DeviceFlow::opencode_go()?)
                .await;
        }
        let flow = if kind.subscription() {
            Some(OAuthFlow::begin(kind)?)
        } else {
            None
        };
        // Release any previous listener before binding the fixed provider callback port.
        self.cancel_login().await;
        let (callback, notice) = match flow.as_ref().map(OAuthFlow::listen).transpose() {
            Ok(callback) => (callback.flatten(), None),
            Err(_) => (
                None,
                Some("Local callback unavailable. Manual paste is still available."),
            ),
        };
        let challenge = json!({"provider":route_name(kind), "method":if kind == Kind::OpenAiCompatible {"compatible_endpoint"} else if flow.is_some() {"oauth"} else {"api_key"}, "url":flow.as_ref().map(|f| f.authorization_url()).or(kind.is_commandcode().then_some(COMMANDCODE_STUDIO_URL)), "automatic":callback.is_some(), "notice":notice});
        self.login = Some(PendingLogin {
            kind,
            flow,
            callback,
            device: None,
            compatible_endpoint: None,
            started: Instant::now(),
        });
        Ok(challenge)
    }
    /// Testable and host-injectable OpenCode Go device login start.
    pub async fn begin_login_with_device(
        &mut self,
        name: &str,
        flow: DeviceFlow,
    ) -> Result<Value, AppError> {
        let kind = route(name)?;
        if !kind.supports_device_login() {
            return Err(AppError::Config(
                "only opencode-go supports device login".into(),
            ));
        }
        self.begin_device_login(kind, flow).await
    }
    async fn begin_device_login(
        &mut self,
        kind: Kind,
        flow: DeviceFlow,
    ) -> Result<Value, AppError> {
        self.cancel_login().await;
        let authorization =
            tokio::time::timeout(DEVICE_REQUEST_TIMEOUT, flow.start(CancellationToken::new()))
                .await
                .map_err(|_| {
                    AppError::Config("device login start timed out; run /login again".into())
                })??;
        let challenge = json!({
            "provider": route_name(kind),
            "method": "device",
            "url": authorization.verification_uri_complete(),
            "verification_url": authorization.verification_uri_complete(),
            "user_code": authorization.user_code(),
            "interval": authorization.interval().as_secs(),
            "expires_in": authorization.expires_in().as_secs(),
            "automatic": false,
            "notice": "Open the URL in a browser, enter the code, and approve access. This login finishes automatically."
        });
        self.login = Some(PendingLogin {
            kind,
            flow: None,
            callback: None,
            device: Some(PendingDevice {
                flow,
                authorization,
            }),
            compatible_endpoint: None,
            started: Instant::now(),
        });
        Ok(challenge)
    }
    /// Poll one device token response. Pending and slow-down results retain the
    /// pending login; terminal results consume it.
    pub async fn poll_login_device(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<Value, AppError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled.into());
        }
        let mut pending = self
            .login
            .take()
            .ok_or_else(|| AppError::Config("no pending login; run /login again".into()))?;
        let Some(mut device) = pending.device.take() else {
            self.login = Some(pending);
            return Err(AppError::Config(
                "login is not a pending device login".into(),
            ));
        };
        if pending.started.elapsed() > device.authorization.expires_in() {
            return Err(AppError::Config(
                "device code expired; run /login again".into(),
            ));
        }
        let result = tokio::time::timeout(
            DEVICE_REQUEST_TIMEOUT,
            device.flow.poll(&mut device.authorization, cancel.clone()),
        )
        .await
        .map_err(|_| AppError::Config("device login poll timed out".into()))?;
        let provider = route_name(pending.kind);
        let kind = pending.kind;
        match result? {
            DevicePoll::Pending | DevicePoll::SlowDown => {
                let interval = device.authorization.interval();
                pending.device = Some(device);
                self.login = Some(pending);
                Ok(json!({
                    "provider": provider,
                    "method": "device",
                    "status": "pending",
                    "interval": interval.as_secs(),
                }))
            }
            DevicePoll::Authorized(credential) => self.save_oauth_login(kind, credential),
            DevicePoll::Expired => Err(AppError::Config(
                "device code expired; run /login again".into(),
            )),
            DevicePoll::Denied => Err(AppError::Config("device authorization was denied".into())),
        }
    }
    /// Drive the whole device flow. The server runs this in a background task
    /// after returning the challenge, so pending and slow-down responses never
    /// hold the command loop.
    pub async fn complete_login_device(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<Value, AppError> {
        loop {
            if cancel.is_cancelled() {
                self.login = None;
                return Err(ModelError::Cancelled.into());
            }
            let value = self.poll_login_device(cancel.clone()).await?;
            if value["status"] == "success" {
                return Ok(value);
            }
            let delay = value["interval"]
                .as_u64()
                .map(Duration::from_secs)
                .unwrap_or(Duration::from_secs(5))
                .max(Duration::from_secs(1));
            tokio::select! {
                _ = cancel.cancelled() => {
                    self.login = None;
                    return Err(ModelError::Cancelled.into());
                }
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
    fn save_oauth_login(&self, kind: Kind, credential: Credential) -> Result<Value, AppError> {
        let store = crate::state::credential_store(&self.config.state_dir);
        let provider = kind.credential_id();
        let account = store.upsert_account(provider, credential)?;
        // Keep any existing API-key account and use this OAuth account from now on.
        store.select(provider, Some(&account.id))?;
        let _ = crate::model_discovery::invalidate(&self.config.state_dir, kind);
        Ok(json!({
            "provider": route_name(kind),
            "method": "device",
            "status": "success",
            "account": account.id,
            "message": "Signed in to the OpenCode Go subscription. Existing API keys were preserved. Use /model to select opencode-go."
        }))
    }
    pub async fn cancel_login(&mut self) {
        if let Some(login) = self.login.take()
            && let Some(callback) = login.callback
        {
            callback.close().await;
        }
    }
    pub async fn wait_login_callback(&mut self) -> Result<Callback, AppError> {
        let Some(login) = self.login.as_mut() else {
            return std::future::pending().await;
        };
        let Some(callback) = login.callback.as_mut() else {
            return std::future::pending().await;
        };
        match callback.receive().await {
            Some(callback) => Ok(callback),
            None => {
                login.callback = None;
                Err(AppError::Config(
                    "Automatic callback stopped. Paste the redirect URL or restart /login.".into(),
                ))
            }
        }
    }
    pub async fn finish_callback(
        &mut self,
        mut callback: Callback,
        cancel: CancellationToken,
    ) -> Result<Value, AppError> {
        let input = std::mem::replace(&mut callback.input, Err(ModelError::Cancelled));
        let result = match input {
            Ok(input) => self.finish_login(input.expose(), cancel).await,
            Err(error) => {
                self.cancel_login().await;
                Err(error.into())
            }
        };
        callback.reply(result.is_ok()).await;
        result
    }
    pub async fn finish_login(
        &mut self,
        input: &str,
        cancel: CancellationToken,
    ) -> Result<Value, AppError> {
        if self
            .login
            .as_ref()
            .is_some_and(|login| login.device.is_some())
        {
            return Err(AppError::Config(
                "OpenCode Go device login completes automatically; wait or cancel".into(),
            ));
        }
        let pending = self
            .login
            .take()
            .ok_or_else(|| AppError::Config("no pending login; run /login again".into()))?;
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled.into());
        }
        if pending.started.elapsed() > Duration::from_secs(600) {
            return Err(AppError::Config("login expired; run /login again".into()));
        }
        if input.len() > 16384 || input.contains('\0') {
            return Err(AppError::Config("invalid login input".into()));
        }
        if pending.kind == Kind::OpenAiCompatible {
            return self.finish_compatible_login(pending, input, cancel).await;
        }
        let credential = match pending.flow {
            Some(flow) => tokio::time::timeout(
                Duration::from_secs(60),
                flow.exchange(input, cancel.clone()),
            )
            .await
            .map_err(|_| AppError::Config("login request timed out; run /login again".into()))??,
            None => Credential::ApiKey {
                key: resolve_key(Some(input.trim()), None, None)?,
            },
        };
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled.into());
        }
        let store = crate::state::credential_store(&self.config.state_dir);
        let account = store.upsert_account(pending.kind.credential_id(), credential.clone())?;
        if let Some(email) = QuotaClient::new()
            .profile_email(pending.kind, &credential, cancel.clone())
            .await
        {
            let _ = store.label_if_empty(pending.kind.credential_id(), &account.id, &email);
        }
        let _ = crate::model_discovery::invalidate(&self.config.state_dir, pending.kind);
        let message = if pending.kind == Kind::CommandCode {
            "Command Code API key saved. Launch environment keys take precedence. Use /model to select commandcode."
        } else if pending.kind == Kind::CommandCodeSub {
            "Command Code subscription key saved. Use /model to select commandcode-sub."
        } else if pending.kind.subscription() {
            "Signed in. Use /model to select this subscription route."
        } else if pending.kind == Kind::OpenCodeGo {
            "Go API key saved. Launch environment keys take precedence. Use /model to select opencode-go. This route never falls back to Zen."
        } else {
            "API key saved. Launch environment keys take precedence. Use /model to select the API route (API billing)."
        };
        Ok(json!({"provider":route_name(pending.kind),"message":message,"account":account.id}))
    }

    async fn finish_compatible_login(
        &mut self,
        mut pending: PendingLogin,
        input: &str,
        cancel: CancellationToken,
    ) -> Result<Value, AppError> {
        let Some(endpoint) = pending.compatible_endpoint.take() else {
            let endpoint = input.trim();
            if endpoint.is_empty() || endpoint.len() > 4096 {
                self.login = Some(pending);
                return Err(AppError::Config("Enter a valid endpoint URL.".into()));
            }
            if let Err(error) = spore_models::http::HttpProvider::new(
                Kind::OpenAiCompatible,
                "validation",
                spore_models::auth::Secret::new(String::new()),
                Some(endpoint),
                None,
            ) {
                self.login = Some(pending);
                return Err(error.into());
            }
            pending.compatible_endpoint = Some(endpoint.to_owned());
            self.login = Some(pending);
            return Ok(
                json!({"provider":"openai-compatible", "method":"compatible_key", "automatic":false}),
            );
        };
        let key = if input.trim().is_empty() {
            spore_models::auth::Secret::new(String::new())
        } else {
            resolve_key(Some(input.trim()), None, None)?
        };
        let models = spore_models::discovery::fetch(
            Kind::OpenAiCompatible,
            key.clone(),
            Some(&endpoint),
            cancel.clone(),
        )
        .await?;
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled.into());
        }
        let model = &models[0].id;
        let store = crate::state::credential_store(&self.config.state_dir);
        let account = store.upsert_account(
            Kind::OpenAiCompatible.credential_id(),
            Credential::ApiKey { key },
        )?;
        store.select(Kind::OpenAiCompatible.credential_id(), Some(&account.id))?;
        let settings =
            crate::settings_store::Store::new(self.config.state_dir.join("settings.json"));
        settings.configure_compatible(&endpoint, model)?;
        let previous = self.config.clone();
        self.config.provider = Some(Kind::OpenAiCompatible);
        self.config.endpoint = Some(endpoint);
        if let Err(error) = self.select_model("openai-compatible", model) {
            self.config = previous;
            return Err(error);
        }
        Ok(
            json!({"provider":"openai-compatible", "message":"Endpoint configured. Use /model to choose a discovered model."}),
        )
    }
}

/// Device, inode, length, modification time and change time of a journal.
type JournalStamp = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(unix)]
fn journal_stamp(file: &std::fs::File) -> std::io::Result<JournalStamp> {
    use std::os::unix::fs::MetadataExt;
    let data = file.metadata()?;
    Ok((
        data.dev(),
        data.ino(),
        data.len(),
        data.mtime(),
        data.mtime_nsec(),
        data.ctime(),
        data.ctime_nsec(),
    ))
}

#[cfg(not(unix))]
fn journal_stamp(file: &std::fs::File) -> std::io::Result<JournalStamp> {
    let data = file.metadata()?;
    let modified = data
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let nanos = i64::from(modified.subsec_nanos());
    Ok((0, 0, data.len(), modified.as_secs() as i64, nanos, 0, 0))
}

const PAGE_COUNT_CACHE_LIMIT: usize = 512;
type PageCounts = std::collections::HashMap<std::path::PathBuf, (JournalStamp, usize, String)>;

/// The page count and last prompt of a journal. An unchanged journal is read
/// once, so a listing does not parse every journal again.
fn session_page_count(path: &std::path::Path, preview: &mut String) -> std::io::Result<usize> {
    static CACHE: std::sync::LazyLock<std::sync::Mutex<PageCounts>> =
        std::sync::LazyLock::new(Default::default);
    let cache = || {
        CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let file = super::open_session_readonly(path)?;
    let stamp = journal_stamp(&file)?;
    if let Some((known, pages, text)) = cache().get(path)
        && *known == stamp
    {
        preview.clone_from(text);
        return Ok(*pages);
    }
    let pages = scan_session_pages(&file, preview)?;
    // A journal that grew during the scan is read again next time.
    if journal_stamp(&file)? == stamp {
        let mut cache = cache();
        if cache.len() >= PAGE_COUNT_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(path.to_owned(), (stamp, pages, preview.clone()));
    }
    Ok(pages)
}

fn scan_session_pages(file: &std::fs::File, preview: &mut String) -> std::io::Result<usize> {
    use std::io::BufRead;

    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut pages = 0;
    let mut detached = false;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        // Ignore an incomplete final record, as the preview reader does.
        if !line.ends_with(b"\n") {
            break;
        }
        let Some(record) = session_record(&line) else {
            continue;
        };
        let entry = record.get("entry").unwrap_or(&record);
        if entry["type"] == "message" && entry["message"]["role"] == "user" {
            // Reuse the complete-record scan: the last prompt may be outside
            // both bounded windows, or include large image attachments.
            *preview = entry["message"]["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
        }
        if let Some(next_detached) = crate::pages::is_page_start(entry) {
            if !detached || !next_detached {
                pages += 1;
            }
            detached = next_detached;
        }
    }
    Ok(pages)
}

/// List sessions for one workspace without taking a writer lock or owning the
/// application. Page counts and the last user preview scan complete records.
pub fn list_sessions_at(config: &Config, session_id: &str) -> Result<Vec<Value>, AppError> {
    list_session_menu(config, session_id, false)
}

/// Trash is project-scoped just like resume; expired identities are never restorable.
pub fn list_trash_at(config: &Config) -> Result<Vec<Value>, AppError> {
    list_session_menu(config, "", true)
}

/// Journals may wrap a record in a versioned `entry` envelope.
fn journal_entry(record: &Value) -> &Value {
    if record.get("entry").is_some() {
        &record["entry"]
    } else {
        record
    }
}

/// Local wall-clock `YYYY-MM-DD HH:mm:ss` for one Unix second. A platform
/// without local time reports UTC, never a guessed offset.
fn local_timestamp(seconds: u64) -> String {
    #[cfg(unix)]
    {
        let time = seconds.min(i64::MAX as u64) as libc::time_t;
        let mut broken: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: `localtime_r` writes only into the provided `tm` value.
        if !unsafe { libc::localtime_r(&time, &mut broken) }.is_null() {
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                broken.tm_year + 1900,
                broken.tm_mon + 1,
                broken.tm_mday,
                broken.tm_hour,
                broken.tm_min,
                broken.tm_sec
            );
        }
    }
    utc_timestamp(seconds)
}

fn utc_timestamp(seconds: u64) -> String {
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let rem = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a civil date, after Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let zipped = days + 719_468;
    let era = zipped.div_euclid(146_097);
    let day_of_era = zipped.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted + 2) / 5 + 1) as u32;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// One session that passed the cheap prefix and tail reads. The full journal
/// scan runs only for the rows that the listing returns.
struct PendingSession {
    candidate: super::SessionCandidate,
    messages: usize,
    last_message_at: Option<u64>,
    deleted_at: Option<u64>,
}

/// Message count and newest accepted prompt time from one journal window. One
/// pass parses each record once, so a listing does not parse a prefix twice.
/// Opening, compacting, or resuming a session writes no prompt-time record.
fn window_summary(bytes: &[u8], skip_header: bool, count_messages: bool) -> (usize, Option<u64>) {
    let mut messages = 0usize;
    let mut newest: Option<u64> = None;
    for record in complete_lines(bytes)
        .skip(usize::from(skip_header))
        .filter_map(session_record)
    {
        if count_messages && is_message(&record) {
            messages += 1;
        }
        let entry = journal_entry(&record);
        if entry["type"] == "message"
            && entry["message"]["role"] == "user"
            && let Some(at) = entry["at"].as_u64()
        {
            newest = Some(newest.map_or(at, |current: u64| current.max(at)));
        }
    }
    (messages, newest)
}

fn list_session_menu(
    config: &Config,
    session_id: &str,
    trash: bool,
) -> Result<Vec<Value>, AppError> {
    let workspace = config.workspace.display().to_string();
    let workspace_value = json!(config.workspace);
    let candidates = if trash {
        super::all_session_candidates(&config.state_dir)
    } else {
        session_candidates(&config.state_dir)
    };
    let mut pending: Vec<PendingSession> = Vec::new();
    for candidate in candidates {
        let deleted_at = if trash {
            if !crate::trash::restorable(
                &config.state_dir,
                &candidate.id,
                std::time::SystemTime::now(),
            ) {
                continue;
            }
            crate::trash::deleted_at(&config.state_dir, &candidate.id)
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|t| t.as_secs())
        } else {
            None
        };
        let Ok(bytes) = read_session_prefix(&candidate.path, SESSION_LIST_PREFIX_BYTES) else {
            continue;
        };
        let Some(header) = session_header(&bytes) else {
            continue;
        };
        if header["entry"]["workspace"] != workspace_value {
            continue;
        }
        // The newest records live at the end of a long journal. Read that
        // window at most once for both the empty-prefix check and the activity
        // scan, so a listing does not read every tail twice.
        let tail: std::cell::OnceCell<Option<Vec<u8>>> = std::cell::OnceCell::new();
        let tail_bytes = || {
            tail.get_or_init(|| read_session_tail(&candidate.path, SESSION_LIST_TAIL_BYTES).ok())
                .as_deref()
        };
        let (mut messages, mut last_message_at) = window_summary(&bytes, true, true);
        if let Some(tail) = tail_bytes() {
            // One oversized first message (a skill activation, for example)
            // does not fit the prefix. The tail still proves the session has
            // content, so it must not look empty. Activity also sits at the
            // end of a long journal, so this one pass supplies both values.
            let (tail_messages, tail_newest) = window_summary(tail, false, messages == 0);
            if messages == 0 {
                messages = tail_messages;
            }
            last_message_at = last_message_at.max(tail_newest);
        }
        if messages == 0 && !trash {
            // Nothing to resume: an empty session never appears in the list.
            continue;
        }
        pending.push(PendingSession {
            candidate,
            messages,
            last_message_at,
            deleted_at,
        });
    }
    if trash {
        pending.sort_by_key(|item| std::cmp::Reverse(item.deleted_at.unwrap_or(0)));
    } else {
        // Newest accepted prompt first. A session without a timestamp sorts
        // last, and the session identity breaks ties.
        pending.sort_by(|left, right| {
            right
                .last_message_at
                .unwrap_or(0)
                .cmp(&left.last_message_at.unwrap_or(0))
                .then_with(|| right.candidate.id.cmp(&left.candidate.id))
        });
    }
    // Page counts need the whole journal, so scan only the rows that survive
    // the bounded result. Ordering does not depend on those counts.
    pending.truncate(128);
    let mut sessions = Vec::with_capacity(pending.len());
    for pending in pending {
        let candidate = pending.candidate;
        let mut preview = String::new();
        let Ok(pages) = session_page_count(&candidate.path, &mut preview) else {
            continue;
        };
        let label = if preview.is_empty() {
            candidate.id.clone()
        } else {
            preview.clone()
        };
        sessions.push(json!({
            "id": candidate.id,
            "workspace": workspace,
            "path": candidate.path.display().to_string(),
            "label": label,
            "preview": preview,
            "modified": candidate.modified_seconds(),
            "last_message_at": pending.last_message_at,
            "last_message_local": pending.last_message_at.map(local_timestamp),
            "messages": pending.messages,
            "pages": pages,
            "current": candidate.id == session_id,
            "deleted_at": pending.deleted_at,
        }));
    }
    Ok(sessions)
}

#[cfg(test)]
mod page_count_tests {
    use super::session_page_count;
    use std::io::Write;

    fn prompt(text: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"version":1,"entry":{"type":"message","message":{"role":"user","text":text}}})
        )
    }

    #[test]
    fn a_changed_journal_is_counted_again_and_a_deleted_one_fails() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("session.jsonl");
        std::fs::write(&journal, prompt("first")).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &journal,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        let count = || {
            let mut preview = String::new();
            session_page_count(&journal, &mut preview).map(|pages| (pages, preview))
        };
        assert_eq!(count().unwrap(), (1, "first".into()));
        assert_eq!(count().unwrap(), (1, "first".into()));
        let mut file = std::fs::File::options()
            .append(true)
            .open(&journal)
            .unwrap();
        file.write_all(prompt("second").as_bytes()).unwrap();
        assert_eq!(count().unwrap(), (2, "second".into()));
        // A record that is still being written is not counted.
        file.write_all(b"{\"entry\":").unwrap();
        assert_eq!(count().unwrap(), (2, "second".into()));
        std::fs::remove_file(&journal).unwrap();
        assert!(count().is_err());
    }
}

#[cfg(test)]
mod quota_error_tests {
    use super::*;

    #[test]
    fn a_claude_rate_limit_names_the_reason() {
        // Captured from the live Claude usage endpoint with the token removed:
        // HTTP 429, {"error":{"type":"rate_limit_error","message":"Rate limited. Please try again later."}}
        assert_eq!(
            quota_error(&spore_models::quota::QuotaError::Http(429)),
            "rate limited"
        );
        assert_eq!(
            quota_error(&spore_models::quota::QuotaError::Network),
            "network error"
        );
        assert_eq!(
            quota_error(&spore_models::quota::QuotaError::Cancelled),
            "timed out"
        );
    }
}
