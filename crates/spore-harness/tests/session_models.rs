use spore_harness::{
    application::Application,
    config::Config,
    default_models::{DefaultModel, DefaultModels},
};
use spore_models::{auth::Credential, http::Kind};

#[tokio::test]
async fn new_session_uses_defaults_without_inheriting_a_manual_pin() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        default_models: Some(DefaultModels {
            primary: Some(DefaultModel {
                provider: Kind::OpenAi,
                model: "gpt-4.1".into(),
                thinking: None,
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    spore_harness::state::credential_store(&config.state_dir)
        .add_account("openai", Credential::api_key("fixture-key"), None)
        .unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    app.switch_session(None).await.unwrap();
    let empty = app.session_id().to_owned();
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    app.prepare_route(&tx).await;
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    assert!(app.config.pinned_model.is_none());
    app.select_model("openai", "gpt-4.1-mini").unwrap();
    app.switch_session(None).await.unwrap();
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    assert!(app.config.pinned_model.is_none());
    let other = app.session_id().to_owned();
    app.switch_session(Some(&empty)).await.unwrap();
    assert_eq!(app.snapshot()["model"], "gpt-4.1-mini");
    app.shutdown().await.unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(&other))
        .await
        .unwrap();
    app.prepare_route(&tx).await;
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn switching_to_a_saved_compatible_model_restores_only_its_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let saved = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        provider: Some(Kind::OpenAiCompatible),
        model: Some("swift-local".into()),
        endpoint: Some("http://127.0.0.1:8081/v1".into()),
        delegation_enabled: false,
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&saved.state_dir).unwrap();
    saved
        .save_yaml(&spore_harness::state::config_path(&saved.state_dir))
        .unwrap();
    let mut active = saved.clone();
    active.provider = Some(Kind::OpenAi);
    active.model = Some("gpt-4.1".into());
    active.endpoint = None;
    let mut app = Application::open(active.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    app.select_model("openai-compatible", "swift-local")
        .unwrap();
    assert_eq!(app.config.endpoint.as_deref(), saved.endpoint.as_deref());
    app.select_model("openai", "gpt-4.1").unwrap();
    assert_eq!(
        app.config.endpoint, None,
        "the compatible endpoint must not leak to OpenAI"
    );
    app.select_model("openai-compatible", "swift-local")
        .unwrap();
    let session = app.session_id().to_owned();
    app.shutdown().await.unwrap();
    drop(app);
    let mut resumed = Application::open(active, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    assert_eq!(resumed.config.provider, Some(Kind::OpenAiCompatible));
    assert_eq!(
        resumed.config.endpoint.as_deref(),
        saved.endpoint.as_deref()
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn compatible_model_never_reuses_another_providers_saved_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        endpoint: Some("http://127.0.0.1:8081/v1".into()),
        delegation_enabled: false,
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    config
        .save_yaml(&spore_harness::state::config_path(&config.state_dir))
        .unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(
        app.select_model("openai-compatible", "swift-local")
            .is_err()
    );
    assert_eq!(app.config.provider, Some(Kind::OpenAi));
    assert_eq!(app.config.endpoint, config.endpoint);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn identical_model_ids_require_explicit_provider_selection_and_resume_the_exact_pair() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let route = |provider| DefaultModel {
        provider,
        model: "gpt-4.1".into(),
        thinking: None,
    };
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        default_models: Some(DefaultModels {
            primary: Some(route(Kind::OpenAi)),
            secondary: Some(route(Kind::OpenCodeGo)),
            ..Default::default()
        }),
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    for provider in [Kind::OpenAi, Kind::OpenCodeGo] {
        spore_harness::state::credential_store(&config.state_dir)
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture"),
                None,
            )
            .unwrap();
    }
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.session_id().to_owned();
    for (name, provider) in [("openai", Kind::OpenAi), ("opencode-go", Kind::OpenCodeGo)] {
        app.select_model(name, "gpt-4.1").unwrap();
        let (events, _receiver) = tokio::sync::mpsc::channel(64);
        app.prepare_route(&events).await;
        assert_eq!(app.config.provider, Some(provider));
        assert_eq!(app.config.model_id(), "gpt-4.1");
        assert_eq!(app.snapshot()["provider"], name);
        assert_eq!(app.snapshot()["model"], "gpt-4.1");
        let pin = app.config.pinned_model.as_ref().unwrap();
        assert_eq!(pin.provider, provider);
        assert_eq!(pin.model, "gpt-4.1");
    }
    app.switch_session(None).await.unwrap();
    assert_eq!(app.config.provider, Some(Kind::OpenAi));
    app.switch_session(Some(&session)).await.unwrap();
    assert_eq!(app.config.provider, Some(Kind::OpenCodeGo));
    assert_eq!(app.config.model_id(), "gpt-4.1");
    app.shutdown().await.unwrap();
    drop(app);
    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    assert_eq!(resumed.config.provider, Some(Kind::OpenCodeGo));
    assert_eq!(
        resumed.config.pinned_model.as_ref().unwrap().label(),
        "opencode-go/gpt-4.1"
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn each_session_keeps_its_own_mode() {
    use spore_policy::Mode;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        mode: Mode::Act,
        ..Default::default()
    };
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let first = app.session_id().to_owned();
    app.set_mode(Mode::Ask);
    app.switch_session(None).await.unwrap();
    let second = app.session_id().to_owned();
    // A new session starts from the saved default, which is the last mode set.
    assert_eq!(app.snapshot()["mode"], "ask");
    app.set_mode(Mode::Act);
    app.switch_session(Some(&first)).await.unwrap();
    assert_eq!(app.snapshot()["mode"], "ask");
    app.switch_session(Some(&second)).await.unwrap();
    assert_eq!(app.snapshot()["mode"], "act");
    app.shutdown().await.unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(&first))
        .await
        .unwrap();
    assert_eq!(app.snapshot()["mode"], "ask");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_recovered_higher_route_wins_even_while_the_primary_is_exhausted() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let route = |provider, model: &str| {
        Some(DefaultModel {
            provider,
            model: model.into(),
            thinking: None,
        })
    };
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        default_models: Some(DefaultModels {
            primary: route(Kind::OpenAi, "gpt-4.1"),
            secondary: route(Kind::OpenCodeGo, "gpt-4.1"),
            tertiary: route(Kind::CommandCode, "gpt-4.1"),
            ..Default::default()
        }),
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    let store = spore_harness::state::credential_store(&config.state_dir);
    let providers = [Kind::OpenAi, Kind::OpenCodeGo, Kind::CommandCode];
    for provider in providers {
        store
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture"),
                None,
            )
            .unwrap();
    }
    // Report one account's remaining quota, as a usage refresh does.
    let report = |provider: Kind, percent| {
        let now = spore_models::auth::now();
        // Only an exhausted window carries a reset time.
        let reset = if percent == 0 { now + 3600 } else { 0 };
        let id = &store.accounts(provider.credential_id()).unwrap()[0].id;
        store
            .record_remaining(provider.credential_id(), id, percent, reset, now)
            .unwrap();
    };
    report(Kind::OpenAi, 0);
    report(Kind::OpenCodeGo, 0);
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (events, _receiver) = tokio::sync::mpsc::channel(64);
    app.prepare_route(&events).await;
    assert_eq!(app.config.provider, Some(Kind::CommandCode));
    for (recovered, expected) in [
        (Kind::OpenCodeGo, Kind::OpenCodeGo),
        (Kind::OpenAi, Kind::OpenAi),
    ] {
        report(recovered, 50);
        app.prepare_route(&events).await;
        assert_eq!(app.config.provider, Some(expected));
    }
    app.shutdown().await.unwrap();
}
