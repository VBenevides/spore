use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config, roles::RoleRoute, state};
use spore_models::{
    auth::{Credential, Health, Secret, now},
    http::Kind,
};
use std::path::Path;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

fn workspace(root: &Path) -> std::path::PathBuf {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    work
}

fn claude_account(root: &Path) -> String {
    let store = state::credential_store(&root.join("state"));
    store
        .add_account(
            Kind::Claude.credential_id(),
            Credential::OAuth {
                access: Secret::new("claude-access"),
                refresh: Secret::new("claude-refresh"),
                expires_at: now() + 3_600,
                account_id: None,
                org_id: None,
            },
            Some("fallback".into()),
        )
        .unwrap()
        .id
}

fn codex_account(root: &Path) -> String {
    let store = state::credential_store(&root.join("state"));
    store
        .add_account(
            Kind::Codex.credential_id(),
            Credential::OAuth {
                access: Secret::new("codex-access"),
                refresh: Secret::new("codex-refresh"),
                expires_at: now() + 3_600,
                account_id: None,
                org_id: None,
            },
            Some("primary".into()),
        )
        .unwrap()
        .id
}

fn config(root: &Path) -> Config {
    let state_dir = root.join("state");
    state::ensure_private_dir(&state_dir).unwrap();
    Config {
        workspace: workspace(root),
        state_dir,
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(Kind::Codex),
        model: Some("primary-model".into()),
        fallback: Some(RoleRoute {
            provider: Kind::Claude,
            model: "fallback-model".into(),
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn startup_uses_fallback_when_the_primary_has_no_usable_account() {
    let root = tempfile::tempdir().unwrap();
    claude_account(root.path());
    let mut app = Application::open(config(root.path()), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let snapshot = app.snapshot();
    assert_eq!(snapshot["provider"], "claude");
    assert_eq!(snapshot["model"], "fallback-model");
    assert_eq!(snapshot["route_role"], "fallback");
    assert_eq!(snapshot["fallback"], "claude/fallback-model");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_keeps_a_configured_primary_and_a_blocked_primary_uses_fallback() {
    let root = tempfile::tempdir().unwrap();
    let primary = codex_account(root.path());
    claude_account(root.path());
    let mut app = Application::open(config(root.path()), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["provider"], "codex");
    assert_eq!(app.snapshot()["route_role"], "primary");
    app.shutdown().await.unwrap();

    let store = state::credential_store(&root.path().join("state"));
    store
        .set_health(
            Kind::Codex.credential_id(),
            &primary,
            Health::quota("quota exhausted", now(), Some(0)),
        )
        .unwrap();
    let mut app = Application::open(config(root.path()), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["provider"], "claude");
    assert_eq!(app.snapshot()["route_role"], "fallback");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn quota_failure_switches_to_fallback_for_the_next_turn_and_emits_a_notice() {
    let root = tempfile::tempdir().unwrap();
    let store = state::credential_store(&root.path().join("state"));
    store
        .add_account(
            Kind::OpenAi.credential_id(),
            Credential::ApiKey {
                key: Secret::new("primary-key"),
            },
            Some("primary".into()),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let state_dir = root.path().join("state");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 8192];
        let _ = stream.read(&mut buffer).await;
        // The secondary route becomes available only after the request failed,
        // so the same-turn wrapper is not installed. This keeps coverage of the
        // post-error next-turn switch without calling a real provider.
        state::credential_store(&state_dir)
            .add_account(
                Kind::Claude.credential_id(),
                Credential::OAuth {
                    access: Secret::new("claude-access"),
                    refresh: Secret::new("claude-refresh"),
                    expires_at: now() + 3_600,
                    account_id: None,
                    org_id: None,
                },
                Some("fallback".into()),
            )
            .unwrap();
        let body = json!({"error":{"code":"insufficient_quota"}}).to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let mut config = config(root.path());
    config.provider = Some(Kind::OpenAi);
    config.model = Some("primary-model".into());
    config.endpoint = Some(format!("http://{address}/v1/chat/completions"));
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (events, mut receiver) = tokio::sync::mpsc::channel(64);
    let error = app
        .prompt("hello", events, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("quota"),
        "{error}"
    );
    server.await.unwrap();
    let snapshot = app.snapshot();
    assert_eq!(snapshot["provider"], "claude");
    assert_eq!(snapshot["route_role"], "fallback");
    let mut notice = None;
    while let Ok(event) = receiver.try_recv() {
        if let AgentEvent::Notice { message } = event {
            notice = Some(message);
        }
    }
    let notice = notice.expect("a fallback notice");
    assert!(notice.contains("next turn"), "{notice}");
    assert!(!notice.contains("primary-key"), "{notice}");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn set_fallback_and_manual_selection_update_the_route_role() {
    let root = tempfile::tempdir().unwrap();
    codex_account(root.path());
    claude_account(root.path());
    let mut app = Application::open(config(root.path()), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.route_role(), "primary");
    app.set_fallback(Some(RoleRoute {
        provider: Kind::Claude,
        model: "fallback-model".into(),
    }))
    .unwrap();
    assert_eq!(app.snapshot()["fallback"], "claude/fallback-model");
    assert_eq!(app.route_role(), "primary");
    app.select_model("claude", "fallback-model").unwrap();
    assert_eq!(app.route_role(), "fallback");
    app.select_model("claude", "another-model").unwrap();
    assert_eq!(app.route_role(), "custom");
    app.set_fallback(None).unwrap();
    assert_eq!(app.snapshot()["fallback"], serde_json::Value::Null);
    assert!(
        app.set_fallback(Some(RoleRoute {
            provider: Kind::Claude,
            model: "bad model".into(),
        }))
        .is_err()
    );
    app.shutdown().await.unwrap();
}
