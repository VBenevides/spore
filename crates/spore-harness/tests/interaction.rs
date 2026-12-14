use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{
    application::Application, config::Config, sessions::Session, state::credential_store,
};
use spore_models::{auth::Credential, http::Kind};
use std::{
    path::Path,
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;

async fn open(root: &std::path::Path, workspace: &str) -> Application {
    let work = root.join(workspace);
    std::fs::create_dir_all(&work).unwrap();
    Application::open(
        Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            provider: Some(Kind::Codex),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn compatible_login_configures_endpoint_with_an_empty_key() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "compatible").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let read = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..read]).to_lowercase();
        assert!(request.starts_with("get /v1/models "));
        assert!(!request.contains("authorization:"));
        let body = r#"{"data":[{"id":"local-model"}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    assert_eq!(
        app.begin_login("openai-compatible").await.unwrap()["method"],
        "compatible_endpoint"
    );
    app.finish_login(&endpoint, CancellationToken::new())
        .await
        .unwrap();
    app.cancel_login().await;
    assert_ne!(app.config.provider, Some(Kind::OpenAiCompatible));
    app.begin_login("openai-compatible").await.unwrap();
    assert!(
        app.finish_login("http://example.com/v1", CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(
        app.finish_login(&endpoint, CancellationToken::new())
            .await
            .unwrap()["method"],
        "compatible_key"
    );
    app.finish_login("", CancellationToken::new())
        .await
        .unwrap();
    server.await.unwrap();
    assert_eq!(app.config.endpoint.as_deref(), Some(endpoint.as_str()));
    assert_eq!(app.config.provider, Some(Kind::OpenAiCompatible));
    assert_eq!(app.config.model_id(), "local-model");
    let saved = std::fs::read_to_string(root.path().join("state/config.yml")).unwrap();
    assert!(saved.contains(&endpoint));
    assert!(saved.contains("local-model"));
    let key = spore_harness::model_discovery::credential(
        Kind::OpenAiCompatible,
        &app.config.state_dir,
        Some("other-env-key".into()),
    )
    .unwrap();
    assert_eq!(key.expose(), "");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn compatible_login_sends_and_stores_an_optional_key() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "with-key").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let read = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..read]).to_lowercase();
        assert!(request.contains("authorization: bearer fixture-key"));
        let body = r#"{"data":[{"id":"local-model"}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    app.begin_login("openai-compatible").await.unwrap();
    app.finish_login(&endpoint, CancellationToken::new())
        .await
        .unwrap();
    app.finish_login("fixture-key", CancellationToken::new())
        .await
        .unwrap();
    server.await.unwrap();
    let saved = std::fs::read_to_string(root.path().join("state/config.yml")).unwrap();
    assert!(!saved.contains("fixture-key"));
    let key = spore_harness::model_discovery::credential(
        Kind::OpenAiCompatible,
        &app.config.state_dir,
        Some("other-env-key".into()),
    )
    .unwrap();
    assert_eq!(key.expose(), "fixture-key");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_listing_is_workspace_scoped_and_current_session_can_be_selected() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "one").await;
    let first = app.snapshot()["session"].as_str().unwrap().to_owned();
    app.switch_session(Some(&first)).await.unwrap();
    app.switch_session(None).await.unwrap();
    let mut other = open(root.path(), "two").await;
    let sessions = app.list_sessions().unwrap();
    // Sessions with no messages have nothing to resume and are not listed.
    assert!(sessions.is_empty());
    assert!(
        sessions
            .iter()
            .all(|s| s["id"] != other.snapshot()["session"])
    );
    app.shutdown().await.unwrap();
    other.shutdown().await.unwrap();
}

fn private_file(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn set_modified(path: &Path, modified: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

fn write_session(
    state: &Path,
    id: &str,
    workspace: &Path,
    messages: &[&str],
    modified: SystemTime,
) {
    // Deliberately legacy root-level fixtures to keep discovery compatible.
    let path = state.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for text in messages {
        // Activity equals the fixture's file time, so ordering stays meaningful.
        let at = modified
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        session
            .append(json!({"type":"message","at":at,"message":{"role":"user","text":text}}))
            .unwrap();
    }
    drop(session);
    set_modified(&path, modified);
}

#[tokio::test]
async fn session_listing_skips_bad_files_sorts_newest_and_reports_metadata() {
    let root = tempfile::tempdir().unwrap();
    let other_workspace = root.path().join("other");
    std::fs::create_dir(&other_workspace).unwrap();
    let mut app = open(root.path(), "work").await;
    let current = app.snapshot()["session"].as_str().unwrap().to_owned();
    let state = root.path().join("state");
    let workspace = root.path().join("work").canonicalize().unwrap();
    let now = SystemTime::now();

    write_session(
        &state,
        "message-new",
        &workspace,
        &["newest prompt", "follow-up"],
        now - Duration::from_secs(60),
    );
    write_session(
        &state,
        "message-old",
        &workspace,
        &["older prompt"],
        now - Duration::from_secs(120),
    );
    write_session(
        &state,
        "empty",
        &workspace,
        &[],
        now - Duration::from_secs(30),
    );
    write_session(
        &state,
        "other",
        &other_workspace.canonicalize().unwrap(),
        &["other workspace"],
        now - Duration::from_secs(10),
    );
    private_file(&state.join("invalid.jsonl"), b"{not json}\n");
    set_modified(&state.join("invalid.jsonl"), now - Duration::from_secs(5));
    write_session(
        &state,
        "bad-permissions",
        &workspace,
        &["private content"],
        now - Duration::from_secs(15),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            state.join("bad-permissions.jsonl"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        std::os::unix::fs::symlink(state.join("message-new.jsonl"), state.join("alias.jsonl"))
            .unwrap();
    }

    let sessions = app.list_sessions().unwrap();
    let ids: Vec<_> = sessions
        .iter()
        .filter_map(|session| session["id"].as_str())
        .collect();
    assert!(!ids.contains(&current.as_str()));
    assert!(ids.contains(&"message-new"));
    assert!(ids.contains(&"message-old"));
    assert!(!ids.contains(&"empty"));
    assert!(!ids.contains(&"other"));
    assert!(!ids.contains(&"invalid"));
    assert!(!ids.contains(&"bad-permissions"));
    #[cfg(unix)]
    assert!(!ids.contains(&"alias"));

    let newer = sessions
        .iter()
        .find(|session| session["id"] == "message-new")
        .unwrap();
    assert_eq!(newer["workspace"], workspace.display().to_string());
    assert_eq!(
        newer["path"],
        state.join("message-new.jsonl").display().to_string()
    );
    assert_eq!(newer["label"], "follow-up");
    assert_eq!(newer["preview"], "follow-up");
    assert_eq!(newer["messages"], 2);
    assert_eq!(newer["pages"], 2);
    assert_eq!(newer["current"], false);
    assert_eq!(
        newer["last_message_at"],
        json!(
            (now - Duration::from_secs(60))
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        )
    );
    assert!(
        sessions
            .windows(2)
            .all(|pair| pair[0]["last_message_at"].as_u64().unwrap_or(0)
                >= pair[1]["last_message_at"].as_u64().unwrap_or(0))
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_listing_counts_pages_past_preview_and_groups_detached_threads() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let workspace = root.path().join("work").canonicalize().unwrap();
    let path = root.path().join("state/pages.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for record in [
        json!({"type":"message","message":{"role":"user","text":"first"}}),
        json!({"type":"message","message":{"role":"assistant","text":"x".repeat(70_000)}}),
        json!({"type":"btw_message","prompt":"side","reply":"one"}),
        json!({"type":"btw_message","prompt":"follow-up","reply":"two"}),
        json!({"type":"message","message":{"role":"user","text":"second"}}),
        json!({"type":"btw_message","prompt":"another side","reply":"three"}),
    ] {
        session.append(record).unwrap();
    }
    drop(session);
    let sessions = app.list_sessions().unwrap();
    let listed = sessions.iter().find(|s| s["id"] == "pages").unwrap();
    assert_eq!(listed["pages"], 4);
    assert_eq!(listed["preview"], "second");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_listing_previews_last_user_text_with_images_past_both_windows() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let workspace = root.path().join("work").canonicalize().unwrap();
    let path = root.path().join("state/multipart.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    let text = "最新の依頼".repeat(20);
    for message in [
        json!({"role":"user","text":"first prompt"}),
        json!({"role":"assistant","text":"x".repeat(70_000)}),
        json!({"role":"user","text":text,"images":[
            {"media_type":"image/png","data":"a".repeat(70_000),"source":"first.png"},
            {"media_type":"image/png","data":"b".repeat(70_000),"source":"second.png"}
        ]}),
        json!({"role":"assistant","text":"y".repeat(70_000)}),
        json!({"role":"tool","text":"not the user prompt"}),
    ] {
        session
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    drop(session);
    // A partially written final prompt must not replace the last sent message.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"text\":\"unfinished\"}}",
        )
        .unwrap();

    let sessions = app.list_sessions().unwrap();
    let listed = sessions.iter().find(|s| s["id"] == "multipart").unwrap();
    let expected: String = text.chars().take(80).collect();
    assert_eq!(listed["preview"], expected);
    assert_eq!(listed["label"], expected);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_listing_empty_last_user_text_does_not_reuse_first_prompt() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let workspace = root.path().join("work").canonicalize().unwrap();
    write_session(
        &root.path().join("state"),
        "empty-text",
        &workspace,
        &["first prompt", ""],
        SystemTime::now(),
    );
    let sessions = app.list_sessions().unwrap();
    let listed = sessions.iter().find(|s| s["id"] == "empty-text").unwrap();
    assert_eq!(listed["preview"], "");
    assert_eq!(listed["label"], "empty-text");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_selection_changes_route_without_replacing_session_or_policy() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let before = app.snapshot();
    let models = app.list_models().unwrap();
    assert_eq!(models.len(), spore_models::catalog::models().len());
    assert!(
        models
            .iter()
            .any(|model| model["provider"] == "codex" && model["id"] == "gpt-6.2-sol")
    );
    assert!(
        models
            .iter()
            .any(|model| model["provider"] == "claude" && model["id"] == "claude-haiku-4-5")
    );
    assert!(
        models
            .iter()
            .any(|model| model["provider"] == "openai" && model["id"] == "gpt-4.1-mini")
    );
    for model in &models {
        for field in [
            "provider",
            "id",
            "name",
            "context_tokens",
            "output_tokens",
            "reasoning_efforts",
            "label",
            "current",
        ] {
            assert!(
                model.get(field).is_some(),
                "{field} missing from {}",
                model["id"]
            );
        }
        assert!(model["reasoning_efforts"].is_array());
    }

    let gpt = find_model(&models, "openai", "gpt-4.1-mini");
    assert_eq!(gpt["name"], "GPT-4.1 mini");
    assert_eq!(gpt["context_tokens"], 1_047_576);
    assert_eq!(gpt["output_tokens"], 32_768);
    assert_eq!(gpt["reasoning_efforts"], json!([]));
    let label = gpt["label"].as_str().unwrap();
    assert!(
        label.starts_with("openai · GPT-4.1 mini (gpt-4.1-mini)"),
        "{label}"
    );
    assert!(label.contains("ctx 1.05M"), "{label}");
    assert!(label.contains("out 32k"), "{label}");
    assert!(label.contains("reasoning: none"), "{label}");

    let haiku = find_model(&models, "claude", "claude-haiku-4-5");
    assert_eq!(haiku["name"], "Claude Haiku 4.5 (latest)");
    assert_eq!(haiku["context_tokens"], 200_000);
    assert_eq!(haiku["output_tokens"], 64_000);
    let levels = haiku["reasoning_efforts"].as_array().unwrap();
    assert!(levels.iter().any(|level| level == "none"));
    assert!(levels.iter().any(|level| level == "high"));
    let label = haiku["label"].as_str().unwrap();
    assert!(label.contains("ctx 200k"), "{label}");
    assert!(label.contains("out 64k"), "{label}");
    assert!(
        label.contains("reasoning: none,minimal,low,medium,high"),
        "{label}"
    );

    let deepseek = find_model(&models, "opencode-go", "deepseek-v4.1-flash");
    assert_eq!(deepseek["name"], "DeepSeek V4.1 Flash");
    assert_eq!(deepseek["context_tokens"], 1_000_000);
    assert_eq!(deepseek["output_tokens"], 384_000);
    assert_eq!(
        deepseek["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    let label = deepseek["label"].as_str().unwrap();
    assert!(label.contains("ctx 1M"), "{label}");
    assert!(label.contains("out 384k"), "{label}");
    assert!(label.contains("reasoning: low,medium,high,max"), "{label}");

    assert_eq!(models[0]["current"], true);
    app.select_model("claude", "claude-sonnet-4-6").unwrap();
    assert_eq!(app.snapshot()["provider"], "claude");
    assert_eq!(app.snapshot()["session"], before["session"]);
    assert_eq!(app.snapshot()["mode"], before["mode"]);
    assert!(app.select_model("unknown", "bad").is_err());
    assert!(app.select_model("codex", "bad\nmodel").is_err());
    assert_eq!(app.snapshot()["model"], "claude-sonnet-4-6");
    app.select_model("openai", "gpt-4.1").unwrap();
    assert_eq!(app.snapshot()["provider"], "openai");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unselected_provider_reads_the_thinking_ladder_of_its_default_route() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut app = Application::open(
        Config {
            workspace: work,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            provider: None,
            default_models: Some(spore_harness::default_models::DefaultModels {
                primary: Some(spore_harness::default_models::DefaultModel {
                    provider: Kind::OpenCodeGo,
                    model: "deepseek-v4.1-flash".into(),
                    thinking: None,
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        app.snapshot()["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn login_validates_state_cancels_and_never_journals_secrets() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let challenge = app.begin_login("codex").await.unwrap();
    assert_eq!(challenge["method"], "oauth");
    assert!(
        challenge["url"]
            .as_str()
            .unwrap()
            .starts_with("https://auth.openai.com/")
    );
    assert!(
        app.finish_login("fake-code#wrong-state", CancellationToken::new())
            .await
            .is_err()
    );
    app.begin_login("claude").await.unwrap();
    app.cancel_login().await;
    assert!(
        app.finish_login("fake-code#state", CancellationToken::new())
            .await
            .is_err()
    );
    assert!(app.begin_login("unknown").await.is_err());
    assert_eq!(
        app.begin_login("openai").await.unwrap()["method"],
        "api_key"
    );
    let secret = "test-private-key-not-a-real-credential";
    app.finish_login(secret, CancellationToken::new())
        .await
        .unwrap();
    let store = credential_store(&root.path().join("state"));
    assert!(
        matches!(store.get(Kind::OpenAi.credential_id()).unwrap(), Some(Credential::ApiKey { key }) if key.expose() == secret)
    );
    let journal = app.config.sessions_dir().join(format!(
        "{}.jsonl",
        app.snapshot()["session"].as_str().unwrap()
    ));
    assert!(!std::fs::read_to_string(journal).unwrap().contains(secret));
    assert!(!json!(app.snapshot()).to_string().contains(secret));
    app.begin_login("openai").await.unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(app.finish_login("replacement-key", cancel).await.is_err());
    assert!(
        matches!(store.get(Kind::OpenAi.credential_id()).unwrap(), Some(Credential::ApiKey { key }) if key.expose() == secret)
    );
    app.shutdown().await.unwrap();
}

async fn discovery_fixture(status: u16, body: String) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0, "request ended before headers");
            bytes.extend_from_slice(&buffer[..read]);
        }
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).to_string()
    });
    (url, task)
}

async fn open_go(root: &std::path::Path, endpoint: &str) -> Application {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    Application::open(
        Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            endpoint: Some(endpoint.into()),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

fn select_go_oauth(root: &std::path::Path) {
    let store = credential_store(&root.join("state"));
    let account = store
        .add_account(
            "opencode-go",
            Credential::OAuth {
                access: spore_models::auth::Secret::new("go-access"),
                refresh: spore_models::auth::Secret::new("go-refresh"),
                expires_at: spore_models::auth::now() + 3_600,
                account_id: Some("fixture-account".into()),
                org_id: None,
            },
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&account.id)).unwrap();
}

fn go_models() -> String {
    json!({"data":[
        {"id":"deepseek-v4.1-flash"},
        {"id":"kimi-k3"},
        {"id":"glm-5"},
        {"id":"deepseek-v4.1-flash"}
    ]})
    .to_string()
}

fn count(models: &[serde_json::Value], provider: &str, id: &str) -> usize {
    models
        .iter()
        .filter(|model| model["provider"] == provider && model["id"] == id)
        .count()
}

fn find_model<'a>(
    models: &'a [serde_json::Value],
    provider: &str,
    id: &str,
) -> &'a serde_json::Value {
    models
        .iter()
        .find(|model| model["provider"] == provider && model["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn list_models_merges_discovered_go_identities_once_without_a_fallback() {
    let root = tempfile::tempdir().unwrap();
    let (url, server) = discovery_fixture(200, go_models()).await;
    let mut app = open_go(root.path(), &url).await;
    app.add_model("openai", "custom-kept").unwrap();
    select_go_oauth(root.path());
    let (models, app) = tokio::task::spawn_blocking(move || {
        let models = app.list_models().unwrap();
        (models, app)
    })
    .await
    .unwrap();
    assert_eq!(count(&models, "opencode-go", "deepseek-v4.1-flash"), 1);
    assert_eq!(count(&models, "opencode-go", "kimi-k3"), 1);
    assert_eq!(count(&models, "opencode-go", "glm-5"), 1);
    assert_eq!(find_model(&models, "opencode-go", "glm-5")["name"], "GLM 5");
    // Successful discovery does not add the fallback beyond the discovered list.
    assert_eq!(count(&models, "opencode-go", "kimi-k3"), 1);
    // Only the configured route is offered, so rows for other providers are
    // hidden while the OpenCode Go account answers the picker.
    assert_eq!(count(&models, "openai", "custom-kept"), 0);
    assert_eq!(count(&models, "openai", "gpt-4.1-mini"), 0);
    assert_eq!(
        models
            .iter()
            .filter(|model| model["provider"] == "codex")
            .count(),
        0,
        "an unconfigured provider keeps no row"
    );
    let request = server.await.unwrap().to_lowercase();
    assert!(request.starts_with("get /v1/models "));
    assert!(request.contains("authorization: bearer go-access"));
    let mut app = app;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_model_list_keeps_only_configured_providers_and_the_current_route() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let state = root.path().join("state");
    let store = credential_store(&state);
    store
        .add_account(
            "openai-api",
            Credential::ApiKey {
                key: spore_models::auth::Secret::new("fixture-key"),
            },
            Some("work".into()),
        )
        .unwrap();
    let app = Application::open(
        Config {
            workspace: work,
            state_dir: state,
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let models = tokio::task::spawn_blocking(move || {
        let models = app.list_models().unwrap();
        (models, app)
    })
    .await
    .unwrap();
    let (models, mut app) = models;
    assert!(
        models.iter().any(|model| model["provider"] == "openai"),
        "the configured route keeps its rows"
    );
    assert!(
        !models.iter().any(|model| model["provider"] == "codex"),
        "an unconfigured route keeps no row: {models:?}"
    );
    assert!(
        models
            .iter()
            .all(|model| model["configured"] == true || model["current"] == true),
        "every listed row is configured or current"
    );
    assert!(
        !models.is_empty(),
        "a configured route still fills the picker"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_or_empty_go_discovery_keeps_static_catalog_rows_without_duplicates() {
    for (status, body) in [(403, "{}".to_string()), (200, r#"{"data":[]}"#.to_string())] {
        let root = tempfile::tempdir().unwrap();
        let (url, server) = discovery_fixture(status, body).await;
        let app = open_go(root.path(), &url).await;
        select_go_oauth(root.path());
        let (models, app) = tokio::task::spawn_blocking(move || {
            let models = app.list_models().unwrap();
            (models, app)
        })
        .await
        .unwrap();
        assert_eq!(count(&models, "opencode-go", "kimi-k3"), 1);
        assert_eq!(count(&models, "opencode-go", "deepseek-v4.1-flash"), 1);
        assert_eq!(count(&models, "opencode-go", "glm-5"), 0);
        assert_eq!(
            models
                .iter()
                .filter(|model| model["provider"] == "opencode-go")
                .count(),
            spore_models::catalog::models()
                .iter()
                .filter(|model| model.provider == Kind::OpenCodeGo)
                .count()
        );
        assert!(
            server
                .await
                .unwrap()
                .to_lowercase()
                .contains("bearer go-access")
        );
        let mut app = app;
        app.shutdown().await.unwrap();
    }
}
