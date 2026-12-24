use serde_json::{Value, json};
use spore_harness::{
    application::{Application, api_proxy_provider},
    config::Config,
    default_models::{DefaultModel, DefaultModels},
    roles::{Role, RoleRoute, RoleTable},
    settings_store::Store,
    state,
};
use spore_models::{
    auth::{Credential, Health, now},
    http::Kind,
};
use spore_protocol::settings::Update;
use std::{collections::BTreeMap, path::Path};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

fn config(root: &Path) -> Config {
    std::fs::create_dir_all(root.join("work")).unwrap();
    state::ensure_private_dir(&root.join("state")).unwrap();
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider_retries: 0,
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        pinned_model: Some(RoleRoute::parse("openai/gpt-4.1").unwrap()),
        default_models: Some(DefaultModels {
            primary: Some(DefaultModel {
                provider: Kind::OpenAi,
                model: "gpt-4.1-mini".into(),
                thinking: None,
            }),
            secondary: Some(DefaultModel {
                provider: Kind::OpenAi,
                model: "gpt-4.1".into(),
                thinking: None,
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn pin_round_trips_and_null_restores_auto_without_changing_defaults() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.pinned_model = None;
    let path = state::config_path(&config.state_dir);
    config.save_yaml(&path).unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    let snapshot = store.snapshot(&config).unwrap();
    let pin = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "pinned_model")
        .unwrap();
    assert_eq!(pin.value, "auto");
    assert_eq!(pin.default, "auto");
    let primary = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "default_models.primary")
        .unwrap();
    assert!(pin.order < primary.order);
    for value in [json!("openai/gpt-4.1"), Value::Null] {
        store
            .apply(&Update {
                revision: store.snapshot(&config).unwrap().revision,
                changes: BTreeMap::from([("pinned_model".into(), value.clone())]),
            })
            .unwrap();
        let saved = Config::load(&path).unwrap();
        assert_eq!(
            saved.pinned_model.as_ref().map(RoleRoute::label),
            value.as_str().map(str::to_owned)
        );
        assert_eq!(saved.default_models, config.default_models);
    }
}

#[test]
fn all_roles_and_explicit_proxy_routes_resolve_to_pin() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.roles.insert(
        "default".into(),
        RoleRoute::parse("claude/other-model").unwrap(),
    );
    config.roles.insert(
        "smol".into(),
        RoleRoute::parse("codex/other-model").unwrap(),
    );
    let table = RoleTable::from_config(&config);
    for role in Role::ALL {
        assert_eq!(&table.resolve(role), config.pinned_model.as_ref().unwrap());
    }
    state::credential_store(&config.state_dir)
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::api_key("fixture-key"),
            None,
        )
        .unwrap();
    let proxy = api_proxy_provider(&config, "claude/other-model").unwrap();
    assert_eq!(proxy.model().id, "gpt-4.1");
}

#[tokio::test]
async fn launch_pin_is_honored_but_a_new_session_uses_default_routes() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let store = state::credential_store(&config.state_dir);
    let account = store
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::api_key("fixture-key"),
            None,
        )
        .unwrap();
    store
        .set_health(
            Kind::OpenAi.credential_id(),
            &account.id,
            Health::quota("quota exhausted", now(), Some(0)),
        )
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.config.model_id(), "gpt-4.1");
    app.switch_session(None).await.unwrap();
    assert_eq!(app.config.model_id(), "gpt-4.1-mini");
    assert_eq!(app.config.provider, Some(Kind::OpenAi));
    assert!(app.config.pinned_model.is_none());
    app.select_model("openai", "gpt-4.1-mini").unwrap();
    assert_eq!(
        app.config.pinned_model.as_ref().unwrap().label(),
        "openai/gpt-4.1-mini"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn settings_pin_switches_the_live_provider_and_survives_resume() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let credentials = state::credential_store(&config.state_dir);
    for provider in [Kind::OpenAi, Kind::OpenCodeGo] {
        credentials
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture-key"),
                None,
            )
            .unwrap();
    }
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let defaults = app.config.default_models.clone();
    let target = RoleRoute::parse("opencode-go/hy4-flash").unwrap();
    app.set_session_pin(Some(target.clone())).unwrap();
    assert_eq!(app.config.pinned_model, Some(target.clone()));
    assert_eq!(app.config.provider, Some(Kind::OpenCodeGo));
    assert_eq!(app.config.model_id(), "hy4-flash");
    assert_eq!(app.snapshot()["provider"], "opencode-go");
    assert_eq!(app.snapshot()["model"], "hy4-flash");
    assert_eq!(app.config.default_models, defaults);
    let last_model = app
        .display_records()
        .iter()
        .rev()
        .find(|record| record["type"] == "model")
        .unwrap();
    assert_eq!(last_model["provider"], "opencode-go");
    assert_eq!(last_model["model"], "hy4-flash");
    assert_eq!(last_model["pinned"], true);
    app.switch_session(None).await.unwrap();
    app.switch_session(Some(&session)).await.unwrap();
    assert_eq!(app.config.pinned_model, Some(target));
    assert_eq!(app.snapshot()["model"], "hy4-flash");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn clearing_the_pin_keeps_the_resumed_session_unpinned() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    state::credential_store(&config.state_dir)
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::api_key("fixture-key"),
            None,
        )
        .unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(
        app.config.pinned_model.is_some(),
        "the launch pin is active before the change"
    );
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();

    app.set_session_pin(None).unwrap();
    assert!(app.config.pinned_model.is_none(), "the pin is gone at once");

    app.switch_session(None).await.unwrap();
    app.switch_session(Some(&session)).await.unwrap();
    assert!(
        app.config.pinned_model.is_none(),
        "the resumed session must not restore the cleared pin"
    );
    assert_eq!(
        app.config.model_id(),
        "gpt-4.1",
        "the session keeps the route and only drops the pin"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn quota_error_with_no_other_model_keeps_the_pin_and_says_so() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    state::credential_store(&config.state_dir)
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::api_key("fixture-key"),
            None,
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.endpoint = Some(format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    ));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 8192];
            let count = stream.read(&mut buffer).await.unwrap();
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buffer[..count]).into_owned());
            let body = json!({"error":{"code":"insufficient_quota"}}).to_string();
            stream.write_all(format!("HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
    });
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    for _ in 0..2 {
        let (events, mut receiver) = tokio::sync::mpsc::channel(64);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.prompt("hello", events, CancellationToken::new()),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(app.config.provider, Some(Kind::OpenAi));
        assert_eq!(app.config.model_id(), "gpt-4.1");
        let mut notices = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let spore_agent::AgentEvent::Notice { message } = event {
                notices.push(message);
            }
        }
        assert!(
            notices
                .iter()
                .any(|message| message.contains("Quota ended for openai/gpt-4.1")
                    && message.contains("Select another provider/model explicitly")),
            "{notices:?}"
        );
        assert!(notices.iter().all(|message| !message.contains("Switched")));
    }
    server.abort();
    // Scope the guard so it never spans the `shutdown` await below.
    {
        let requests = seen.lock().unwrap();
        assert!(!requests.is_empty(), "the pinned route was never called");
        assert!(
            requests.iter().all(|r| r.contains("\"model\":\"gpt-4.1\"")),
            "{requests:?}"
        );
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn pinned_quota_error_keeps_the_selected_pair_even_when_another_provider_has_the_model() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.default_models = Some(DefaultModels {
        primary: Some(DefaultModel {
            provider: Kind::OpenAi,
            model: "gpt-4.1-mini".into(),
            thinking: None,
        }),
        secondary: Some(DefaultModel {
            provider: Kind::OpenCodeGo,
            model: "gpt-4.1".into(),
            thinking: None,
        }),
        ..Default::default()
    });
    let store = state::credential_store(&config.state_dir);
    for provider in [Kind::OpenAi, Kind::OpenCodeGo] {
        store
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture-key"),
                None,
            )
            .unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.endpoint = Some(format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    ));
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer).await.unwrap();
            let body = json!({"error":{"code":"insufficient_quota"}}).to_string();
            stream.write_all(format!("HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
    });
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (events, mut receiver) = tokio::sync::mpsc::channel(64);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.prompt("hello", events, CancellationToken::new()),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    server.abort();
    let mut notices = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if let spore_agent::AgentEvent::Notice { message } = event {
            notices.push(message);
        }
    }
    assert!(
        notices.iter().any(
            |message| message.contains("Quota ended for openai/gpt-4.1.")
                && message.contains("Select another provider/model explicitly")
        ),
        "{notices:?}"
    );
    assert!(notices.iter().all(|message| !message.contains("Switched")));
    let (events, _receiver) = tokio::sync::mpsc::channel(64);
    app.prepare_route(&events).await;
    assert_eq!(app.config.provider, Some(Kind::OpenAi));
    assert_eq!(app.config.model_id(), "gpt-4.1");
    assert_eq!(
        app.config.pinned_model.as_ref().unwrap().label(),
        "openai/gpt-4.1"
    );
    assert_eq!(app.snapshot()["provider"], "openai");
    assert_eq!(app.snapshot()["model"], "gpt-4.1");
    app.shutdown().await.unwrap();
}

async fn failing_server(status: &'static str, body: Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let body = body.to_string();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer).await.unwrap();
            stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
    });
    format!("http://{address}/v1/chat/completions")
}

async fn notices_of(app: &mut Application) -> (bool, Vec<String>) {
    let (events, mut receiver) = tokio::sync::mpsc::channel(64);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        app.prompt("hello", events, CancellationToken::new()),
    )
    .await
    .unwrap();
    let mut notices = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if let spore_agent::AgentEvent::Notice { message } = event {
            notices.push(message);
        }
    }
    (result.is_err(), notices)
}

#[tokio::test]
async fn non_quota_failure_never_switches_a_pinned_model() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.default_models = Some(DefaultModels {
        primary: Some(DefaultModel {
            provider: Kind::OpenCodeGo,
            model: "fallback-model".into(),
            thinking: None,
        }),
        ..Default::default()
    });
    let store = state::credential_store(&config.state_dir);
    for provider in [Kind::OpenAi, Kind::OpenCodeGo] {
        store
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture-key"),
                None,
            )
            .unwrap();
    }
    config.endpoint = Some(
        failing_server(
            "400 Bad Request",
            json!({"error":{"code":"invalid_request"}}),
        )
        .await,
    );
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (failed, notices) = notices_of(&mut app).await;
    assert!(failed);
    assert!(
        notices.iter().all(|m| !m.contains("Switched")),
        "{notices:?}"
    );
    assert_eq!(app.config.model_id(), "gpt-4.1");
    assert!(app.config.pinned_model.is_some());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_fallback_without_quota_leads_to_the_next_default_slot() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    let slot = |provider, model: &str| {
        Some(DefaultModel {
            provider,
            model: model.into(),
            thinking: None,
        })
    };
    config.pinned_model = None;
    config.default_models = Some(DefaultModels {
        primary: slot(Kind::OpenAi, "gpt-4.1"),
        secondary: slot(Kind::OpenCodeGo, "first-fallback"),
        tertiary: slot(Kind::Anthropic, "second-fallback"),
        ..Default::default()
    });
    let store = state::credential_store(&config.state_dir);
    for provider in [Kind::OpenAi, Kind::OpenCodeGo, Kind::Anthropic] {
        store
            .add_account(
                provider.credential_id(),
                Credential::api_key("fixture-key"),
                None,
            )
            .unwrap();
    }
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    for (exhausted, next_provider, next_model) in [
        (Kind::OpenAi, Kind::OpenCodeGo, "first-fallback"),
        (Kind::OpenCodeGo, Kind::Anthropic, "second-fallback"),
    ] {
        let account = store
            .active(exhausted.credential_id(), now())
            .unwrap()
            .unwrap();
        store
            .set_health(
                exhausted.credential_id(),
                &account.id,
                Health::quota("quota exhausted", now(), Some(0)),
            )
            .unwrap();
        let (events, mut receiver) = tokio::sync::mpsc::channel(64);
        app.prepare_route(&events).await;
        assert_eq!(app.config.provider, Some(next_provider));
        assert_eq!(app.config.model_id(), next_model);
        assert!(app.config.pinned_model.is_none());
        assert_eq!(app.snapshot()["model"], next_model);
        assert!(matches!(
            receiver.try_recv().unwrap(),
            spore_agent::AgentEvent::Notice { message }
                if message.contains("switched to") && message.contains(next_model)
        ));
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn launch_pin_beats_the_route_recorded_in_a_resumed_session() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    state::credential_store(&config.state_dir)
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::api_key("fixture-key"),
            None,
        )
        .unwrap();
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    // Journal an unpinned fallback route, as default routing would.
    app.set_session_pin(None).unwrap();
    app.select_model("openai", "gpt-4.1-mini").unwrap();
    app.shutdown().await.unwrap();
    drop(app);
    let mut path = config.clone();
    path.pinned_model = Some(RoleRoute::parse("openai/gpt-4.1").unwrap());
    let mut app = Application::open(path, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    assert_eq!(app.config.model_id(), "gpt-4.1");
    assert!(app.config.pinned_model.is_some());
    app.shutdown().await.unwrap();
}
