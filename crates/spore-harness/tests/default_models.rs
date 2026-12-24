use serde_json::json;
use spore_harness::{
    application::Application,
    config::Config,
    default_models::{DefaultModel, DefaultModels},
    settings_store::Store,
};
use spore_models::{
    ReasoningEffort,
    auth::{Credential, Health, Secret, now},
    http::Kind,
};
use spore_protocol::settings::Update;
use std::{collections::BTreeMap, path::Path};

fn defaults() -> DefaultModels {
    DefaultModels {
        primary: Some(DefaultModel {
            provider: Kind::Codex,
            model: "gpt-6.1-sol".into(),
            thinking: Some(ReasoningEffort::High),
        }),
        secondary: Some(DefaultModel {
            provider: Kind::Claude,
            model: "claude-opus-4-6".into(),
            thinking: Some(ReasoningEffort::Max),
        }),
        tertiary: Some(DefaultModel {
            provider: Kind::OpenCodeGo,
            model: "go-model".into(),
            thinking: None,
        }),
        quaternary: Some(DefaultModel {
            provider: Kind::OpenCode,
            model: "zen-model".into(),
            thinking: None,
        }),
        ..Default::default()
    }
}

fn config(root: &Path) -> Config {
    std::fs::create_dir_all(root.join("work")).unwrap();
    spore_harness::state::ensure_private_dir(&root.join("state")).unwrap();
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        default_models: Some(defaults()),
        ..Default::default()
    }
}

#[tokio::test]
async fn saved_routes_resolve_an_unselected_model_and_keep_a_valid_active_route() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = None;
    config.model = None;
    config.default_models = Some(DefaultModels::default());
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(app.config.provider.is_none());
    let route = DefaultModel {
        provider: Kind::OpenAi,
        model: "gpt-4.1".into(),
        thinking: None,
    };
    spore_harness::state::credential_store(&config.state_dir)
        .add_account("openai-api", Credential::api_key("fixture-key"), None)
        .unwrap();
    config.default_models.as_mut().unwrap().primary = Some(route.clone());
    app.apply_model_route_settings(&config).unwrap();
    assert_eq!(app.config.provider, Some(Kind::OpenAi));
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    config.default_models.as_mut().unwrap().primary = Some(DefaultModel {
        model: "gpt-4.1-mini".into(),
        ..route
    });
    app.apply_model_route_settings(&config).unwrap();
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    assert_eq!(
        app.config
            .default_models
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .model,
        "gpt-4.1-mini"
    );
    app.shutdown().await.unwrap();
}

#[test]
fn saves_each_slot_with_thinking_and_preserves_untouched_slots() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let path = spore_harness::state::config_path(&config.state_dir);
    config.save_yaml(&path).unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    let snapshot = store.snapshot(&config).unwrap();
    let update = Update {
        revision: snapshot.revision,
        changes: BTreeMap::from([
            (
                "default_models.tertiary".into(),
                json!({"provider":"codex","model":"gpt-6.1-sol","thinking":"low"}),
            ),
            ("default_models.quaternary".into(), json!(null)),
        ]),
    };
    assert_eq!(
        spore_protocol::settings::restart_keys(&update.changes).len(),
        2
    );
    store.apply(&update).unwrap();
    let persisted = Config::load(&path).unwrap();
    let routes = persisted.default_models.unwrap();
    assert_eq!(routes.primary, defaults().primary);
    assert_eq!(routes.secondary, defaults().secondary);
    assert_eq!(
        routes.tertiary.unwrap().thinking,
        Some(ReasoningEffort::Low)
    );
    assert!(routes.quaternary.is_none());
    assert!(
        store.apply(&update).is_err(),
        "stale revisions must not overwrite routes"
    );
}

#[test]
fn stale_route_thinking_is_resolved_in_the_saved_configuration() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let path = spore_harness::state::config_path(&config.state_dir);
    config.save_yaml(&path).unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    let update = Update {
        revision: store.snapshot(&config).unwrap().revision,
        changes: BTreeMap::from([(
            "default_models.primary".into(),
            json!({"provider":"openai","model":"gpt-4.1","thinking":"high"}),
        )]),
    };
    store.apply(&update).unwrap();
    let persisted = Config::load(&path).unwrap();
    let primary = persisted.default_models.unwrap().primary.unwrap();
    assert_eq!(primary.provider, Kind::OpenAi);
    assert_eq!(primary.model, "gpt-4.1");
    assert_eq!(primary.thinking, None);
}

#[tokio::test]
async fn startup_resolves_an_unsupported_saved_default_route_thinking() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = Some(Kind::OpenCodeGo);
    config.model = Some("gpt-6-luna-decision".into());
    config.reasoning_effort = Some(ReasoningEffort::High);
    config.default_models = Some(DefaultModels {
        primary: Some(DefaultModel {
            provider: Kind::OpenCodeGo,
            model: "gpt-6-luna-decision".into(),
            thinking: Some(ReasoningEffort::High),
        }),
        ..Default::default()
    });
    spore_harness::state::credential_store(&config.state_dir)
        .add_account("opencode-go", Credential::api_key("fixture-go"), None)
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.provider, Some(Kind::OpenCodeGo));
    assert_eq!(app.config.model_id(), "gpt-6-luna-decision");
    assert_eq!(app.config.reasoning_effort, None);
    assert_eq!(app.snapshot()["reasoning_effort"], json!(null));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_exhausts_accounts_before_advancing_through_all_default_routes() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let store = spore_harness::state::credential_store(&config.state_dir);
    let oauth = |id: &str| Credential::OAuth {
        access: Secret::new(format!("fixture-{id}")),
        refresh: Secret::new(format!("refresh-{id}")),
        expires_at: now() + 3600,
        account_id: Some(id.into()),
        org_id: None,
    };
    let first = store
        .add_account("codex", oauth("first"), Some("first".into()))
        .unwrap();
    let second = store
        .add_account("codex", oauth("second"), Some("second".into()))
        .unwrap();
    store.add_account("claude", oauth("claude"), None).unwrap();
    store
        .add_account("opencode-go", Credential::api_key("fixture-go"), None)
        .unwrap();
    store
        .add_account("opencode", Credential::api_key("fixture-zen"), None)
        .unwrap();
    let blocked = || Health::quota("test quota", now(), None);
    store.set_health("codex", &first.id, blocked()).unwrap();
    for (slot, provider, model, thinking) in [
        ("primary", Kind::Codex, "gpt-6.1-sol", json!("high")),
        ("secondary", Kind::Claude, "claude-opus-4-6", json!("max")),
        ("tertiary", Kind::OpenCodeGo, "go-model", json!(null)),
        ("quaternary", Kind::OpenCode, "zen-model", json!(null)),
    ] {
        let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        assert_eq!(app.config.provider, Some(provider));
        assert_eq!(app.config.model_id(), model);
        assert_eq!(app.route_role(), slot);
        assert_eq!(app.snapshot()["reasoning_effort"], thinking);
        if slot == "primary" {
            assert_eq!(store.active("codex", now()).unwrap().unwrap().id, second.id);
            app.set_thinking(Some("low".into())).unwrap();
            assert_eq!(
                app.config
                    .default_models
                    .as_ref()
                    .unwrap()
                    .primary
                    .as_ref()
                    .unwrap()
                    .thinking,
                Some(ReasoningEffort::Low)
            );
        }
        app.shutdown().await.unwrap();
        for account in store.accounts(provider.credential_id()).unwrap() {
            store
                .set_health(provider.credential_id(), &account.id, blocked())
                .unwrap();
        }
    }
    // Reopening after a cooldown reset tries primary again, not the last fallback.
    store
        .set_health("codex", &first.id, Health::default())
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "primary");
    assert_eq!(app.snapshot()["reasoning_effort"], "high");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_skips_a_route_whose_exhausted_window_resets_later() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let store = spore_harness::state::credential_store(&config.state_dir);
    let oauth = |id: &str| Credential::OAuth {
        access: Secret::new(format!("fixture-{id}")),
        refresh: Secret::new(format!("refresh-{id}")),
        expires_at: now() + 3600,
        account_id: Some(id.into()),
        org_id: None,
    };
    let codex = store.add_account("codex", oauth("codex"), None).unwrap();
    store.add_account("claude", oauth("claude"), None).unwrap();
    // The 5h window is empty and resets in an hour. The short quota cooldown
    // has already lapsed, which used to put the primary back in rotation.
    let mut health = Health::quota("quota exhausted", now() - 1, Some(0));
    health.cooldown_until = now() - 1;
    health.reset_at = now() + 3600;
    store.set_health("codex", &codex.id, health).unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "secondary");
    assert_eq!(app.config.model_id(), "claude-opus-4-6");
    app.shutdown().await.unwrap();
    // Once the reported window resets, the primary is tried again.
    let mut health = Health::quota("quota exhausted", now() - 1, Some(0));
    health.cooldown_until = now() - 1;
    health.reset_at = now() - 1;
    store.set_health("codex", &codex.id, health).unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "primary");
    app.shutdown().await.unwrap();
}

#[test]
fn legacy_defaults_and_explicit_launch_overrides_remain_supported() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = Some(Kind::Codex);
    config.model = Some("gpt-6.1-sol".into());
    config.reasoning_effort = Some(ReasoningEffort::Low);
    config.default_models = None;
    config.fallback = Some(spore_harness::roles::RoleRoute {
        provider: Kind::Claude,
        model: "claude-opus-4-6".into(),
    });
    let migrated = config.effective_default_models();
    assert_eq!(
        migrated.primary.unwrap().thinking,
        Some(ReasoningEffort::Low)
    );
    assert_eq!(migrated.secondary.unwrap().provider, Kind::Claude);
    assert!(migrated.tertiary.is_none());
    config.default_models = Some(defaults());
    config
        .save_yaml(&spore_harness::state::config_path(&config.state_dir))
        .unwrap();
    spore_harness::settings_store::apply_defaults(
        &mut config,
        &["--model".into(), "gpt-6.1-sol".into()],
    )
    .unwrap();
    assert!(config.default_model_override);
    assert_eq!(config.default_models, Some(defaults()));
}

#[tokio::test]
async fn legacy_startup_fallback_does_not_replace_the_displayed_primary_default() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.default_models = None;
    config.provider = Some(Kind::Codex);
    config.model = Some("gpt-6.1-sol".into());
    config.reasoning_effort = Some(ReasoningEffort::High);
    config.fallback = Some(spore_harness::roles::RoleRoute {
        provider: Kind::Claude,
        model: "claude-opus-4-6".into(),
    });
    spore_harness::state::credential_store(&config.state_dir)
        .add_account(
            "claude",
            Credential::OAuth {
                access: Secret::new("fixture-claude"),
                refresh: Secret::new("fixture-refresh"),
                expires_at: now() + 3600,
                account_id: None,
                org_id: None,
            },
            None,
        )
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.provider, Some(Kind::Claude));
    let snapshot = spore_harness::settings::inventory(&app.config);
    let primary = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "default_models.primary")
        .unwrap();
    assert_eq!(primary.value["provider"], "codex");
    assert_eq!(primary.value["thinking"], "high");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn new_sessions_do_not_reuse_another_providers_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = Some(Kind::OpenAiCompatible);
    config.model = Some("local-model".into());
    config.endpoint = Some("http://127.0.0.1:8081".into());
    spore_harness::state::credential_store(&config.state_dir)
        .add_account(
            "codex",
            Credential::OAuth {
                access: Secret::new("fixture-codex"),
                refresh: Secret::new("fixture-refresh"),
                expires_at: now() + 3600,
                account_id: None,
                org_id: None,
            },
            None,
        )
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.provider, Some(Kind::Codex));
    assert_eq!(app.config.endpoint, None);
    let original = app.session_id().to_owned();
    app.switch_session(None).await.unwrap();
    assert_eq!(app.config.provider, Some(Kind::Codex));
    assert_eq!(app.config.endpoint, None);
    let second = app.session_id().to_owned();
    app.switch_session(Some(&original)).await.unwrap();
    assert_eq!(app.config.endpoint, None);
    app.switch_session(Some(&second)).await.unwrap();
    assert_eq!(app.config.endpoint, None);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn new_sessions_preserve_the_matching_providers_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = Some(Kind::Codex);
    config.endpoint = Some("http://127.0.0.1:8081".into());
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.provider, Some(Kind::Codex));
    assert_eq!(
        app.config.endpoint.as_deref(),
        Some("http://127.0.0.1:8081")
    );
    app.switch_session(None).await.unwrap();
    assert_eq!(app.config.provider, Some(Kind::Codex));
    assert_eq!(
        app.config.endpoint.as_deref(),
        Some("http://127.0.0.1:8081")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_selection_is_restored_only_for_its_session() {
    let root = tempfile::tempdir().unwrap();
    let mut app = Application::open(config(root.path()), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let original = app.session_id().to_owned();
    let default_model = app.snapshot()["model"].clone();
    app.select_model("claude", "claude-opus-4-6").unwrap();
    app.set_thinking(Some("max".into())).unwrap();
    assert_eq!(
        app.config.pinned_model.as_ref().unwrap().label(),
        "claude/claude-opus-4-6"
    );
    app.switch_session(None).await.unwrap();
    assert_ne!(app.session_id(), original);
    assert_eq!(app.snapshot()["model"], default_model);
    assert!(app.config.pinned_model.is_none());
    let second = app.session_id().to_owned();
    app.set_thinking(None).unwrap();
    app.select_model("openai", "gpt-4.1").unwrap();
    app.switch_session(Some(&original)).await.unwrap();
    assert_eq!(app.route_role(), "secondary");
    assert_eq!(app.snapshot()["reasoning_effort"], "max");
    app.switch_session(Some(&second)).await.unwrap();
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    app.shutdown().await.unwrap();
    let mut reopened = Application::open(
        config(root.path()),
        std::env::current_exe().unwrap(),
        Some(&original),
    )
    .await
    .unwrap();
    assert_eq!(reopened.snapshot()["model"], "claude-opus-4-6");
    assert_eq!(reopened.snapshot()["reasoning_effort"], "max");
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn empty_slots_keep_their_names_and_an_empty_configuration_selects_no_model() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.default_models.as_mut().unwrap().primary = None;
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "secondary");
    assert_eq!(app.snapshot()["reasoning_effort"], "max");
    app.shutdown().await.unwrap();
    config.provider = Some(Kind::Codex);
    config.model = Some("gpt-6.1-sol".into());
    config.default_models = Some(DefaultModels::default());
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "none");
    assert!(app.config.provider.is_none());
    assert!(app.config.model.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_route_flags_override_the_session_without_changing_default_preferences() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.provider = Some(Kind::Claude);
    config.model = Some("claude-opus-4-6".into());
    config.reasoning_effort = Some(ReasoningEffort::Low);
    spore_harness::settings_store::apply_defaults(
        &mut config,
        &[
            "--provider".into(),
            "claude".into(),
            "--model".into(),
            "claude-opus-4-6".into(),
        ],
    )
    .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.provider, Some(Kind::Claude));
    assert_eq!(app.snapshot()["reasoning_effort"], "low");
    assert_eq!(app.config.default_models, Some(defaults()));
    app.switch_session(None).await.unwrap();
    assert!(app.config.provider.is_some());
    assert!(!app.config.default_model_override);
    assert_eq!(app.config.default_models, Some(defaults()));
    app.shutdown().await.unwrap();
}
