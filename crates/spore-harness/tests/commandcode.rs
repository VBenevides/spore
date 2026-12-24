use spore_harness::{application::Application, config::Config};
use spore_models::{auth::Credential, http::Kind};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn commandcode_logs_in_with_an_api_key_and_lists_its_models() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();

    let challenge = app.begin_login("commandcode").await.unwrap();
    assert_eq!(challenge["provider"], "commandcode");
    assert_eq!(challenge["method"], "api_key");
    assert_eq!(challenge["url"], "https://commandcode.ai/studio");
    let result = app
        .finish_login("commandcode-fixture-key", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["provider"], "commandcode");
    assert!(
        result["message"]
            .as_str()
            .is_some_and(|m| m.contains("API key saved")),
        "{result}"
    );
    let store = spore_harness::state::credential_store(&config.state_dir);
    let account = store.accounts("commandcode").unwrap().remove(0);
    assert!(matches!(account.credential, Credential::ApiKey { .. }));

    let models = app.list_models().unwrap();
    let model = models
        .iter()
        .find(|model| model["provider"] == "commandcode" && model["id"] == "gpt-6-sol")
        .expect("bundled commandcode model");
    assert_eq!(model["configured"], true);
    assert!(model["label"].as_str().unwrap().contains("API billing"));
    assert!(
        models
            .iter()
            .any(|model| model["provider"] == "commandcode" && model["id"] == "claude-sonnet-5")
    );

    app.select_model("commandcode", "gpt-6-sol").unwrap();
    assert_eq!(app.config.provider, Some(Kind::CommandCode));
    assert_eq!(app.snapshot()["provider"], "commandcode");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn commandcode_sub_is_a_separate_route_with_its_own_credentials() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();

    let challenge = app.begin_login("commandcode-sub").await.unwrap();
    assert_eq!(challenge["provider"], "commandcode-sub");
    assert_eq!(challenge["url"], "https://commandcode.ai/studio");
    let result = app
        .finish_login("commandcode-sub-fixture-key", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["provider"], "commandcode-sub");
    let store = spore_harness::state::credential_store(&config.state_dir);
    assert_eq!(store.accounts("commandcode-sub").unwrap().len(), 1);
    assert!(store.accounts("commandcode").unwrap().is_empty());

    let models = app.list_models().unwrap();
    let sub = models
        .iter()
        .find(|m| m["provider"] == "commandcode-sub" && m["id"] == "gpt-6-sol")
        .expect("subscription model");
    assert_eq!(sub["configured"], true);
    assert!(sub["label"].as_str().unwrap().contains("subscription"));
    assert!(
        !models
            .iter()
            .any(|m| m["provider"] == "commandcode" && m["configured"] == true),
        "the API route must stay unconfigured"
    );

    app.select_model("commandcode-sub", "gpt-6-sol").unwrap();
    assert_eq!(app.config.provider, Some(Kind::CommandCodeSub));
    app.shutdown().await.unwrap();
}
