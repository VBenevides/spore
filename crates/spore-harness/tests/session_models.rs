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
