use spore_harness::{
    application::Application,
    config::Config,
    default_models::{DefaultModel, DefaultModels},
    roles::RoleRoute,
    state::credential_store,
};
use spore_models::{auth::Credential, http::Kind};

fn route(provider: Kind, model: &str) -> DefaultModel {
    DefaultModel {
        provider,
        model: model.into(),
        thinking: None,
    }
}

fn config(root: &std::path::Path, pinned: RoleRoute) -> Config {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    Config {
        workspace: work,
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(pinned.provider),
        model: Some(pinned.model.clone()),
        pinned_model: Some(pinned),
        default_models: Some(DefaultModels {
            primary: Some(route(Kind::OpenCodeGo, "primary-model")),
            secondary: Some(route(Kind::OpenCode, "secondary-model")),
            tertiary: Some(route(Kind::OpenAi, "tertiary-model")),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn credentials(config: &Config) {
    let store = credential_store(&config.state_dir);
    for (provider, key) in [
        ("opencode-go", "primary-test-key"),
        ("opencode", "secondary-test-key"),
        ("openai", "tertiary-test-key"),
    ] {
        store
            .add_account(provider, Credential::api_key(key), None)
            .unwrap();
    }
}

#[tokio::test]
async fn unpinning_selects_the_first_default_route_with_quota() {
    let root = tempfile::tempdir().unwrap();
    let pinned = RoleRoute {
        provider: Kind::OpenAi,
        model: "pinned-model".into(),
    };
    let config = config(root.path(), pinned);
    credentials(&config);
    let store = credential_store(&config.state_dir);
    let account = store.accounts("opencode-go").unwrap().remove(0);
    store
        .mark_quota("opencode-go", &account.id, spore_models::auth::now())
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["model"], "pinned-model");
    app.set_session_pin(None).unwrap();
    app.refresh_route_after_unpin().unwrap();
    let snapshot = app.snapshot();
    assert_eq!(snapshot["provider"], "opencode");
    assert_eq!(snapshot["model"], "secondary-model");
    assert!(app.config.pinned_model.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unpinning_the_primary_route_keeps_the_model_and_clears_the_pin() {
    let root = tempfile::tempdir().unwrap();
    let pinned = RoleRoute {
        provider: Kind::OpenCodeGo,
        model: "primary-model".into(),
    };
    let config = config(root.path(), pinned);
    credentials(&config);
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(app.config.pinned_model.is_some());
    app.set_session_pin(None).unwrap();
    app.refresh_route_after_unpin().unwrap();
    assert_eq!(app.snapshot()["provider"], "opencode-go");
    assert_eq!(app.snapshot()["model"], "primary-model");
    assert!(app.config.pinned_model.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_explicit_pin_keeps_its_route_when_defaults_change() {
    let root = tempfile::tempdir().unwrap();
    let pinned = RoleRoute {
        provider: Kind::OpenAi,
        model: "pinned-model".into(),
    };
    let config = config(root.path(), pinned.clone());
    credentials(&config);
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    app.refresh_route_after_unpin().unwrap();
    assert_eq!(app.snapshot()["model"], "pinned-model");
    assert_eq!(app.config.pinned_model, Some(pinned));
    app.shutdown().await.unwrap();
}
