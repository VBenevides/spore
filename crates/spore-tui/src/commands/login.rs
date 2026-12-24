//! Login, provider, account, and add-model pickers.
//!
//! Provider identity comes from the shared catalog in `spore_protocol::providers`.
//! This module only maps the catalog and account state to picker rows.

use super::pickers::{PickerKind, Rail, RailFocus};
use super::{Choice, ChoiceAction, Pending, Picker};
use crate::sanitize;
use crate::usage_panel::account_label;
use spore_protocol::{AccountKind, AccountStatus, AccountSummary, Command};

/// First login step. The two categories keep subscription and API-billing
/// routes from appearing in the same provider list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginCategory {
    Subscription,
    ApiKeys,
}

impl LoginCategory {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Subscription => "Log in · Subscription",
            Self::ApiKeys => "Log in · API Keys",
        }
    }

    fn providers(self) -> Vec<&'static str> {
        spore_protocol::providers::login_names(matches!(self, Self::Subscription)).collect()
    }
}

pub(super) fn login_category_choices() -> Vec<Choice> {
    [
        ("Subscription", LoginCategory::Subscription),
        ("API Keys", LoginCategory::ApiKeys),
    ]
    .into_iter()
    .map(|(label, category)| Choice {
        label: label.into(),
        model: None,
        action: ChoiceAction::LoginCategory(category),
    })
    .collect()
}

fn login_provider_label(provider: &str, category: LoginCategory) -> &'static str {
    match (category, provider) {
        (LoginCategory::Subscription, "codex") => "Codex · ChatGPT subscription",
        (LoginCategory::Subscription, "claude") => "Claude · subscription",
        (LoginCategory::Subscription, "commandcode-sub") => "Command Code · subscription",
        (LoginCategory::Subscription, "opencode-go") => "opencode-go · Go subscription (OAuth)",
        (LoginCategory::ApiKeys, "openai") => "OpenAI · API key (API billing)",
        (LoginCategory::ApiKeys, "openai-compatible") => {
            "OpenAI-compatible Endpoint · API key (optional)"
        }
        (LoginCategory::ApiKeys, "anthropic") => "Anthropic · API key (API billing)",
        (LoginCategory::ApiKeys, "commandcode") => "Command Code · API key",
        (LoginCategory::ApiKeys, "opencode") => "opencode · API key",
        (LoginCategory::ApiKeys, "opencode-go") => "opencode-go · API key",
        _ => "Unknown provider",
    }
}

pub(super) fn login_provider_choices(category: LoginCategory) -> Vec<Choice> {
    category
        .providers()
        .into_iter()
        .map(|provider| Choice {
            label: login_provider_label(provider, category).into(),
            model: None,
            action: ChoiceAction::Send(
                Command::Login {
                    provider: provider.into(),
                },
                Pending::Challenge,
            ),
        })
        .collect()
}

/// Shared provider list for the add-model menu. Established routes keep
/// descriptive text; other routes show their id and any credential state
/// available from settings.
pub(super) fn provider_choices(login: bool, auth: impl Fn(&str) -> Option<String>) -> Vec<Choice> {
    spore_protocol::providers::names()
        .map(|provider| {
            let label: String = match (provider, login) {
                ("codex", true) => "Codex · ChatGPT subscription".into(),
                ("codex", false) => "Codex · subscription".into(),
                ("claude", _) => "Claude · subscription".into(),
                ("commandcode", _) => "Command Code · API key".into(),
                ("commandcode-sub", _) => "Command Code · subscription".into(),
                ("openai", true) => "OpenAI · API key (API billing)".into(),
                ("openai", false) => "OpenAI · API billing".into(),
                ("openai-compatible", _) => "OpenAI-compatible Endpoint".into(),
                ("anthropic", true) => "Anthropic · API key (API billing)".into(),
                ("anthropic", false) => "Anthropic · API billing".into(),
                _ => auth(provider)
                    .map(|state| format!("{provider} · {state}"))
                    .unwrap_or_else(|| provider.into()),
            };
            let action = if login {
                ChoiceAction::Send(
                    Command::Login {
                        provider: provider.into(),
                    },
                    Pending::Challenge,
                )
            } else {
                ChoiceAction::Provider(provider.into())
            };
            Choice {
                label,
                model: None,
                action,
            }
        })
        .collect()
}

pub(super) fn add_model_choices(models: &Picker, provider: &str) -> Vec<Choice> {
    let mut rows: Vec<(String, String)> = models
        .items
        .iter()
        .filter_map(|choice| {
            let model = choice.model.as_ref()?;
            (model.provider == provider).then(|| (model.model_id.clone(), choice.label.clone()))
        })
        .collect();
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    rows.dedup_by(|left, right| left.0 == right.0);
    rows.into_iter()
        .map(|(model, label)| Choice {
            label,
            model: None,
            action: ChoiceAction::Send(
                Command::AddModel {
                    provider: provider.into(),
                    model,
                },
                Pending::Models,
            ),
        })
        .collect()
}

const CUSTOM_MODEL_CHOICE: &str = "Type a custom model ID…";

pub(super) fn custom_model_choice(provider: &str) -> Choice {
    Choice {
        label: CUSTOM_MODEL_CHOICE.into(),
        model: None,
        action: ChoiceAction::AddModelInput(provider.into()),
    }
}

fn account_status_label(account: &AccountSummary) -> String {
    match account.status {
        AccountStatus::Ok => "ok".into(),
        AccountStatus::Error => "error".into(),
        AccountStatus::Quota => match account.remaining_percent {
            Some(percent) => format!("quota · {percent}% left"),
            None => "quota".into(),
        },
    }
}

fn last_used_suffix(account: &AccountSummary) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    format!(
        " · last used {}",
        crate::usage_panel::format_last_used(account.last_used_at, now)
    )
}

fn account_choice(account: &AccountSummary) -> Choice {
    let marker = if account.active { "✓ " } else { "  " };
    let kind = match account.kind {
        AccountKind::OAuth => "OAuth",
        AccountKind::ApiKey => "API key",
    };
    Choice {
        label: sanitize(&format!(
            "{marker}{} · {} · {kind} · {}",
            account.provider,
            account_label(account),
            account_status_label(account)
        )) + &last_used_suffix(account),
        model: None,
        action: ChoiceAction::Send(
            Command::SelectAccount {
                provider: account.provider.clone(),
                account_id: account.account_id.clone(),
            },
            Pending::AccountSelect,
        ),
    }
}

/// Build a provider-grouped account picker. The selected identity is retained
/// across refreshes so logout does not jump to the first row.
pub(super) fn provider_accounts_picker(
    accounts: &[AccountSummary],
    provider: &str,
    focus: Option<&(String, String)>,
) -> Picker {
    let accounts = accounts
        .iter()
        .filter(|account| account.provider == provider)
        .cloned()
        .collect::<Vec<_>>();
    let mut picker = accounts_picker(&accounts, focus);
    picker.title = format!(
        "{} accounts",
        spore_protocol::settings::title(&format!("auth.{provider}"))
    );
    picker.items.push(Choice {
        label: "+ Add account".into(),
        model: None,
        action: ChoiceAction::Send(
            Command::Login {
                provider: provider.into(),
            },
            Pending::Challenge,
        ),
    });
    picker
}

pub(super) fn accounts_picker(
    accounts: &[AccountSummary],
    focus: Option<&(String, String)>,
) -> Picker {
    let mut ordered = accounts.to_vec();
    // The server sends each provider's accounts in the stored priority order, and
    // a stable provider sort keeps that order inside the group.
    ordered.sort_by(|left, right| left.provider.cmp(&right.provider));
    let selected = focus
        .and_then(|(provider, account_id)| {
            ordered.iter().position(|account| {
                &account.provider == provider && &account.account_id == account_id
            })
        })
        .unwrap_or_else(|| {
            ordered
                .iter()
                .position(|account| account.active)
                .unwrap_or(0)
        });
    Picker {
        title: "Accounts".into(),
        items: ordered.iter().map(account_choice).collect(),
        selected,
        kind: PickerKind::Accounts,
        filter: String::new(),
        searching: false,
        rail: Rail::default(),
        focus: RailFocus::Models,
        usage: None,
        expanded: false,
    }
}
