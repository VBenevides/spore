use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, state::credential_store};
use spore_models::{
    auth::{Credential, Secret},
    http::Kind,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn account_rpc_lists_selects_logs_out_and_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let provider = Kind::OpenAi.credential_id();
    let store = credential_store(&config.state_dir);
    let first = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("first-secret"),
            },
            Some("primary".into()),
        )
        .unwrap();
    let second = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("second-secret"),
            },
            None,
        )
        .unwrap();
    store
        .add_account(
            Kind::Claude.credential_id(),
            Credential::OAuth {
                access: Secret::new("claude-access-secret"),
                refresh: Secret::new("claude-refresh-secret"),
                expires_at: 1_700_000_000,
                account_id: None,
                org_id: None,
            },
            None,
        )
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

    let (response, events) = exchange(
        &mut lines,
        &mut write,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["version"], 1);
    assert_eq!(
        response["result"]["state"]["accounts"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "initialize exposes the sanitized roster"
    );
    assert_eq!(account_events(&events), 0);

    let (response, events) =
        exchange(&mut lines, &mut write, "list", "list_accounts", json!({})).await;
    assert!(response.get("error").is_none(), "{response}");
    let accounts = response["result"]["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 3);
    let openai: Vec<_> = accounts
        .iter()
        .filter(|account| account["provider"] == provider)
        .collect();
    assert_eq!(openai.len(), 2);
    assert_eq!(
        openai
            .iter()
            .filter(|account| account["active"] == true)
            .count(),
        1
    );
    assert!(openai.iter().any(|account| {
        account["account_id"] == first.id
            && account["label"] == "primary"
            && account["kind"] == "api_key"
    }));
    assert!(accounts.iter().any(|account| {
        account["provider"] == Kind::Claude.credential_id()
            && account["kind"] == "oauth"
            && account["expires_at"] == 1_700_000_000
    }));
    let notification = only_account_event(&events);
    assert_eq!(
        notification["params"]["data"]["accounts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_no_secrets(&response);
    assert_no_secrets(notification);

    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "list-one",
        "list_accounts",
        json!({"provider": provider}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(
        response["result"]["accounts"].as_array().unwrap().len(),
        2,
        "provider filter returns only that route"
    );

    for (id, method) in [
        ("select-missing", "select_account"),
        ("logout-missing", "logout_account"),
    ] {
        let (response, events) = exchange(
            &mut lines,
            &mut write,
            id,
            method,
            json!({"provider": provider, "account_id": "account-ffffffffffffffff"}),
        )
        .await;
        assert!(response.get("error").is_some(), "{method}: {response}");
        assert_eq!(response["error"]["code"], -32000);
        assert!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("account does not exist")),
            "{method}: {response}"
        );
        assert_eq!(
            account_events(&events),
            0,
            "a failed mutation must not publish accounts_state"
        );
    }
    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "list-after",
        "list_accounts",
        json!({}),
    )
    .await;
    assert_eq!(
        response["result"]["accounts"].as_array().unwrap().len(),
        3,
        "failed mutations changed nothing"
    );

    let (response, events) = exchange(
        &mut lines,
        &mut write,
        "select",
        "select_account",
        json!({"provider": provider, "account_id": second.id}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["selected"]["account_id"], second.id);
    assert!(
        response["result"]["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|account| account["account_id"] == second.id && account["active"] == true)
    );
    let notification = only_account_event(&events);
    assert!(
        notification["params"]["data"]["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|account| account["account_id"] == second.id && account["active"] == true)
    );
    assert_no_secrets(&response);
    assert_no_secrets(notification);

    let (response, events) = exchange(
        &mut lines,
        &mut write,
        "logout",
        "logout_account",
        json!({"provider": provider, "account_id": second.id}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["removed"]["account_id"], second.id);
    let remaining = response["result"]["accounts"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["account_id"], first.id);
    assert_eq!(remaining[0]["active"], true);
    let notification = only_account_event(&events);
    assert_eq!(
        notification["params"]["data"]["accounts"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "the notification carries the full roster, not only the filtered route"
    );
    assert_no_secrets(&response);
    assert_no_secrets(notification);

    // Product policy treats removing the last account like logout: the stored
    // secret is deleted and the provider falls back to host configuration.
    let (response, events) = exchange(
        &mut lines,
        &mut write,
        "logout-last",
        "logout_account",
        json!({"provider": provider, "account_id": first.id}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert!(
        response["result"]["accounts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let notification = only_account_event(&events);
    assert!(
        notification["params"]["data"]["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|account| account["provider"] != provider),
        "the last-account removal is reflected before the response"
    );
    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "list-final",
        "list_accounts",
        json!({}),
    )
    .await;
    assert_eq!(
        response["result"]["accounts"].as_array().unwrap().len(),
        1,
        "only the other provider remains"
    );
    assert_no_secrets(&response);

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn account_priority_can_change_during_a_turn() {
    reorder_during_turn(false).await;
}

#[tokio::test]
async fn read_only_host_rejects_account_priority_changes_during_a_turn() {
    reorder_during_turn(true).await;
}

async fn reorder_during_turn(read_only: bool) {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("script.json");
    let steps = vec![spore_models::scripted::Step {
        reply: spore_models::Reply::default(),
        delay_ms: 30_000,
        ..Default::default()
    }];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let mut config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    let provider = Kind::OpenAi.credential_id();
    let store = credential_store(&config.state_dir);
    let first = store
        .add_account(provider, Credential::api_key("fixture-first"), None)
        .unwrap();
    let second = store
        .add_account(provider, Credential::api_key("fixture-second"), None)
        .unwrap();
    if read_only {
        config.force_read_only_host("test host inspection");
    }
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
    exchange(
        &mut lines,
        &mut write,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let (accepted, _) = exchange(
        &mut lines,
        &mut write,
        "prompt",
        "prompt",
        json!({"text":"hold the turn"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let (moved, events) = exchange(
        &mut lines,
        &mut write,
        "move",
        "move_account",
        json!({"provider":provider,"account_id":second.id,"delta":-1}),
    )
    .await;
    if read_only {
        assert_eq!(moved["error"]["code"], -32000, "{moved}");
        assert!(
            moved["error"]["message"]
                .as_str()
                .unwrap()
                .contains("read-only")
        );
        assert_eq!(account_events(&events), 0);
        assert_eq!(store.accounts(provider).unwrap()[0].id, first.id);
    } else {
        assert!(moved["error"].is_null(), "{moved}");
        assert_eq!(moved["result"]["accounts"][0]["account_id"], second.id);
        assert_eq!(store.accounts(provider).unwrap()[0].id, second.id);
        let roster = &only_account_event(&events)["params"]["data"]["accounts"];
        assert_eq!(roster[0]["account_id"], second.id);
    }
    let (rejected, events) = exchange(
        &mut lines,
        &mut write,
        "missing",
        "move_account",
        json!({"provider":provider,"account_id":"missing","delta":-1}),
    )
    .await;
    assert_eq!(rejected["error"]["code"], -32000, "{rejected}");
    assert_eq!(account_events(&events), 0);
    // Invalid deltas fail in protocol decoding, before an ID is reserved.
    let invalid = json!({"jsonrpc":"2.0","id":"delta","method":"move_account",
        "params":{"provider":provider,"account_id":first.id,"delta":2}});
    write
        .write_all(format!("{invalid}\n").as_bytes())
        .await
        .unwrap();
    let rejected = next(&mut lines).await;
    assert_eq!(rejected["error"]["code"], -32600, "{rejected}");
    assert!(rejected["id"].is_null(), "{rejected}");
    let (state, _) = exchange(&mut lines, &mut write, "state", "state", Value::Null).await;
    assert!(state["result"]["active_turn"].as_str().is_some(), "{state}");
    let (cancelled, _) = exchange(&mut lines, &mut write, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true);
    server.abort();
}

async fn exchange(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    id: &str,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut events = Vec::new();
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, events);
        }
        assert_eq!(
            value["method"], "event",
            "unexpected frame before {id}: {value}"
        );
        events.push(value);
    }
}

async fn next(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

fn account_events(events: &[Value]) -> usize {
    events
        .iter()
        .filter(|event| event["params"]["event"] == "accounts_state")
        .count()
}

fn only_account_event(events: &[Value]) -> &Value {
    let matches: Vec<_> = events
        .iter()
        .filter(|event| event["params"]["event"] == "accounts_state")
        .collect();
    assert_eq!(matches.len(), 1, "expected one accounts_state: {events:?}");
    matches[0]
}

fn assert_no_secrets(value: &Value) {
    let wire = value.to_string();
    for secret in [
        "first-secret",
        "second-secret",
        "claude-access-secret",
        "claude-refresh-secret",
    ] {
        assert!(!wire.contains(secret), "wire value leaked {secret}: {wire}");
    }
}

#[tokio::test]
async fn a_finished_login_publishes_every_account() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let store = credential_store(&config.state_dir);
    store
        .add_account(
            Kind::Claude.credential_id(),
            Credential::OAuth {
                access: Secret::new("claude-access-secret"),
                refresh: Secret::new("claude-refresh-secret"),
                expires_at: 1_700_000_000,
                account_id: None,
                org_id: None,
            },
            Some("claude".into()),
        )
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

    let (response, events) = exchange(
        &mut lines,
        &mut write,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(account_events(&events), 0);

    let (challenge, events) = exchange(
        &mut lines,
        &mut write,
        "begin",
        "login",
        json!({"provider": "openai"}),
    )
    .await;
    assert!(challenge.get("error").is_none(), "{challenge}");
    assert_eq!(challenge["result"]["method"], "api_key");
    assert_eq!(account_events(&events), 0, "the start publishes nothing");

    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":"finish","method":"login_complete","params":{"input":"new-openai-secret"}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut finished = false;
    let event = loop {
        let value = next(&mut lines).await;
        if value["id"] == "finish" {
            assert!(value.get("error").is_none(), "{value}");
            finished = true;
            continue;
        }
        assert_eq!(value["method"], "event", "{value}");
        if finished && value["params"]["event"] == "accounts_state" {
            break value;
        }
    };

    let accounts = event["params"]["data"]["accounts"]
        .as_array()
        .expect("sanitized accounts");
    let providers: Vec<&str> = accounts
        .iter()
        .filter_map(|account| account["provider"].as_str())
        .collect();
    assert_eq!(
        providers,
        ["claude", "openai-api"],
        "one event carries every provider: {event}"
    );
    assert_no_secrets(&event);

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn usage_rpc_returns_the_dashboard_shape_without_accounts() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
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
    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let (response, _) = exchange(&mut lines, &mut write, "usage", "usage", Value::Null).await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["accounts"], json!([]));
    let _ = write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\"}\n")
        .await;
    server.abort();
}

#[tokio::test]
async fn adhd_and_fallback_rpc_update_the_snapshot_and_saved_defaults() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let state_dir = root.path().join("state");
    let config = Config {
        workspace: work,
        state_dir: state_dir.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(Kind::Codex),
        ..Default::default()
    };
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
    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");

    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "adhd-on",
        "set_adhd",
        json!({"enabled":true}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["adhd"], true);

    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "fallback-set",
        "set_fallback",
        json!({"route":"claude/claude-sonnet-4-6"}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["fallback"], "claude/claude-sonnet-4-6");
    assert_eq!(response["result"]["route_role"], "primary");

    let persisted = Config::load(&state_dir.join("config.yml")).unwrap();
    assert!(persisted.adhd);
    assert_eq!(
        persisted.fallback.as_ref().map(|route| route.label()),
        Some("claude/claude-sonnet-4-6".into())
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state_dir.join("settings.json")).unwrap()).unwrap();
    assert!(saved["values"].get("adhd").is_none());
    assert!(saved["values"].get("fallback").is_none());

    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "fallback-clear",
        "set_fallback",
        json!({}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["fallback"], Value::Null);
    let (response, _) = exchange(
        &mut lines,
        &mut write,
        "adhd-off",
        "set_adhd",
        json!({"enabled":false}),
    )
    .await;
    assert_eq!(response["result"]["adhd"], false);
    let persisted = Config::load(&state_dir.join("config.yml")).unwrap();
    assert!(!persisted.adhd);
    assert!(persisted.fallback.is_none());
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state_dir.join("settings.json")).unwrap()).unwrap();
    assert!(saved["values"].get("adhd").is_none());
    assert!(saved["values"].get("fallback").is_none());
    server.abort();
}
