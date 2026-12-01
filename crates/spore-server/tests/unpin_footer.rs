//! Unpinning in settings publishes the resolved default route before the reply.
use serde_json::{Value, json};
use spore_harness::{
    application::Application,
    config::Config,
    default_models::{DefaultModel, DefaultModels},
    roles::RoleRoute,
    state::credential_store,
};
use spore_models::{auth::Credential, http::Kind};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn unpinning_publishes_the_next_default_model_with_quota() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(Kind::OpenAi),
        model: Some("pinned-model".into()),
        pinned_model: Some(RoleRoute {
            provider: Kind::OpenAi,
            model: "pinned-model".into(),
        }),
        default_models: Some(DefaultModels {
            primary: Some(DefaultModel {
                provider: Kind::OpenCodeGo,
                model: "primary-model".into(),
                thinking: None,
            }),
            secondary: Some(DefaultModel {
                provider: Kind::OpenCode,
                model: "secondary-model".into(),
                thinking: None,
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    let store = credential_store(&config.state_dir);
    for (provider, key) in [
        ("opencode-go", "primary-test-key"),
        ("opencode", "secondary-test-key"),
        ("openai", "pinned-test-key"),
    ] {
        store
            .add_account(provider, Credential::api_key(key), None)
            .unwrap();
    }
    let account = store.accounts("opencode-go").unwrap().remove(0);
    store
        .mark_quota("opencode-go", &account.id, spore_models::auth::now())
        .unwrap();
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let server = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    for request in [
        json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"settings","method":"get_settings"}),
    ] {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let line = lines.next_line().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == request["id"] {
                assert!(value["error"].is_null(), "{value}");
                if request["id"] == "settings" {
                    let update = json!({"jsonrpc":"2.0","id":"apply","method":"apply_settings","params":{
                        "revision":value["result"]["revision"],
                        "changes":{"pinned_model":null}
                    }});
                    write
                        .write_all(format!("{update}\n").as_bytes())
                        .await
                        .unwrap();
                }
                break;
            }
        }
    }
    let mut resolved = false;
    loop {
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["params"]["event"] == "state" {
            let snapshot = &value["params"]["data"]["snapshot"];
            assert_eq!(snapshot["provider"], "opencode");
            assert_eq!(snapshot["model"], "secondary-model");
            resolved = true;
        }
        if value["id"] == "apply" {
            assert!(value["error"].is_null(), "{value}");
            assert!(resolved, "the State event must precede the save reply");
            break;
        }
    }
    drop(write);
    server.abort();
}
