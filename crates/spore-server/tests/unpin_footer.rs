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
    check_unpin(false).await;
}

#[tokio::test]
async fn unpinning_during_a_turn_updates_the_route_after_it_finishes() {
    check_unpin(true).await;
}

async fn check_unpin(during_turn: bool) {
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = unpin_config(root.path(), listener.local_addr().unwrap());
    std::fs::create_dir_all(&config.workspace).unwrap();
    seed_accounts(&config);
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
    handshake_and_unpin(&mut lines, &mut write, during_turn).await;
    watch_unpin_result(&mut lines, &mut write, during_turn).await;
    drop(write);
    server.abort();
}

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

fn unpin_config(root: &std::path::Path, address: std::net::SocketAddr) -> Config {
    Config {
        endpoint: Some(format!("http://{address}/v1")),
        workspace: root.join("work"),
        state_dir: root.join("state"),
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
    }
}

fn seed_accounts(config: &Config) {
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
}

async fn send_line(write: &mut Writer, request: &Value) {
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
}

/// Send one request and return its reply, skipping notifications.
async fn reply_to(lines: &mut Lines, request: &Value) -> Value {
    loop {
        let line = lines.next_line().await.unwrap().unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["id"] == request["id"] {
            assert!(value["error"].is_null(), "{value}");
            return value;
        }
    }
}

async fn handshake_and_unpin(lines: &mut Lines, write: &mut Writer, during_turn: bool) {
    let init = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}});
    send_line(write, &init).await;
    reply_to(lines, &init).await;
    let settings = json!({"jsonrpc":"2.0","id":"settings","method":"get_settings"});
    send_line(write, &settings).await;
    let value = reply_to(lines, &settings).await;
    if during_turn {
        let prompt = json!({"jsonrpc":"2.0","id":"prompt","method":"prompt","params":{"text":"Hold this turn"}});
        send_line(write, &prompt).await;
        let event = reply_to(lines, &prompt).await;
        assert_eq!(event["result"]["accepted"], true, "{event}");
    }
    let update = json!({"jsonrpc":"2.0","id":"apply","method":"apply_settings","params":{
        "revision":value["result"]["revision"],
        "changes":{"pinned_model":null}
    }});
    send_line(write, &update).await;
}

async fn watch_unpin_result(lines: &mut Lines, write: &mut Writer, during_turn: bool) {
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
            if during_turn {
                assert_eq!(value["result"]["deferred"], true, "{value}");
                assert!(!resolved, "the running turn must keep the pinned model");
                write
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"cancel\",\"method\":\"cancel\"}\n")
                    .await
                    .unwrap();
            } else {
                assert!(resolved, "the State event must precede the save reply");
                break;
            }
        }
        if during_turn && resolved {
            break;
        }
    }
}
