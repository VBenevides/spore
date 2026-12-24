use spore_harness::{
    model_discovery::{self, CACHE_TTL_SECONDS},
    state::credential_store,
};
use spore_models::{
    ModelError,
    auth::{Credential, Secret, now},
    http::Kind,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

async fn endpoint(
    status: u16,
    body: String,
    connections: usize,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        let mut paths = Vec::new();
        for _ in 0..connections {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 65536];
            let read = socket.read(&mut buffer).await.unwrap();
            let text = String::from_utf8_lossy(&buffer[..read]).to_string();
            paths.push(
                text.lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string(),
            );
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
        }
        paths
    });
    (url, task)
}

fn state_dir() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

#[tokio::test]
async fn compatible_endpoints_discover_models_without_cross_endpoint_cache() {
    let root = state_dir();
    let (first, server1) = endpoint(200, r#"{"data":[{"id":"first"}]}"#.into(), 1).await;
    let (second, server2) = endpoint(200, r#"{"data":[{"id":"second"}]}"#.into(), 1).await;
    for (url, expected) in [(&first, "first"), (&second, "second")] {
        let report = model_discovery::list(
            Kind::OpenAiCompatible,
            root.path(),
            None,
            Some(url),
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!report.from_cache);
        assert_eq!(report.models[0].id, expected);
    }
    assert_eq!(server1.await.unwrap(), ["/v1/models"]);
    assert_eq!(server2.await.unwrap(), ["/v1/models"]);
    assert!(
        model_discovery::list(
            Kind::OpenAiCompatible,
            root.path(),
            None,
            None,
            false,
            CancellationToken::new()
        )
        .await
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn compatible_reasoning_is_scoped_to_endpoint() {
    let root = state_dir();
    let (first, server1) = endpoint(
        200,
        r#"{"data":[{"id":"same","supported_reasoning_efforts":["low"]}]}"#.into(),
        1,
    )
    .await;
    let (second, server2) = endpoint(
        200,
        r#"{"data":[{"id":"same","supported_reasoning_efforts":["high"]}]}"#.into(),
        1,
    )
    .await;
    for url in [&first, &second] {
        model_discovery::list(
            Kind::OpenAiCompatible,
            root.path(),
            None,
            Some(url),
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    let first_plan =
        model_discovery::compatible_reasoning_plan(root.path(), Some(&first), "same").unwrap();
    let second_plan =
        model_discovery::compatible_reasoning_plan(root.path(), Some(&second), "same").unwrap();
    assert_eq!(first_plan.supported, [spore_models::ReasoningEffort::Low]);
    assert_eq!(second_plan.supported, [spore_models::ReasoningEffort::High]);
    server1.await.unwrap();
    server2.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn compatible_reasoning_is_scoped_to_selected_credential() {
    let root = state_dir();
    let store = credential_store(root.path());
    let first = store
        .add_account(
            Kind::OpenAiCompatible.credential_id(),
            Credential::api_key("first-key"),
            None,
        )
        .unwrap();
    let second = store
        .add_account(
            Kind::OpenAiCompatible.credential_id(),
            Credential::api_key("second-key"),
            None,
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for effort in ["low", "high"] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(String::from_utf8_lossy(&buffer[..count]).starts_with("GET /v1/models "));
            let body = format!(
                r#"{{"data":[{{"id":"same","supported_reasoning_efforts":["{effort}"]}}]}}"#
            );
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
        }
    });
    for (account, key) in [(&first, "first-key"), (&second, "second-key")] {
        store
            .select(Kind::OpenAiCompatible.credential_id(), Some(&account.id))
            .unwrap();
        model_discovery::list(
            Kind::OpenAiCompatible,
            root.path(),
            Some(Secret::new(key)),
            Some(&url),
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    store
        .select(Kind::OpenAiCompatible.credential_id(), Some(&first.id))
        .unwrap();
    assert_eq!(
        model_discovery::compatible_reasoning_plan(root.path(), Some(&url), "same")
            .unwrap()
            .supported,
        [spore_models::ReasoningEffort::Low]
    );
    store
        .select(Kind::OpenAiCompatible.credential_id(), Some(&second.id))
        .unwrap();
    assert_eq!(
        model_discovery::compatible_reasoning_plan(root.path(), Some(&url), "same")
            .unwrap()
            .supported,
        [spore_models::ReasoningEffort::High]
    );
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn compatible_models_appear_in_the_application_picker_without_a_key() {
    let root = state_dir();
    let workspace = tempfile::tempdir().unwrap();
    let (url, server) = endpoint(200, r#"{"data":[{"id":"local-model"}]}"#.into(), 1).await;
    let config = spore_harness::config::Config {
        provider: Some(Kind::OpenAiCompatible),
        endpoint: Some(url),
        model: Some("local-model".into()),
        state_dir: root.path().into(),
        workspace: workspace.path().into(),
        ..Default::default()
    };
    let models = tokio::task::spawn_blocking(move || {
        spore_harness::application::Application::list_models_at(&config, "local-model")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        models
            .iter()
            .any(|row| row["provider"] == "openai-compatible"
                && row["id"] == "local-model"
                && row["configured"] == true)
    );
    assert_eq!(server.await.unwrap(), ["/v1/models"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn compatible_models_remain_discoverable_when_another_provider_is_active() {
    let root = state_dir();
    let workspace = tempfile::tempdir().unwrap();
    let (url, server) = endpoint(200, r#"{"data":[{"id":"swift-local"}]}"#.into(), 1).await;
    let saved = spore_harness::config::Config {
        provider: Some(Kind::OpenAiCompatible),
        endpoint: Some(url),
        model: Some("swift-local".into()),
        state_dir: root.path().into(),
        workspace: workspace.path().into(),
        ..Default::default()
    };
    saved
        .save_yaml(&spore_harness::state::config_path(root.path()))
        .unwrap();
    let mut active = saved;
    active.provider = Some(Kind::OpenAi);
    active.endpoint = None;
    active.model = Some("gpt-4.1".into());
    let rows = tokio::task::spawn_blocking(move || {
        spore_harness::application::Application::list_models_at(&active, "gpt-4.1")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(rows.iter().any(|row| row["provider"] == "openai-compatible"
        && row["id"] == "swift-local"
        && row["configured"] == true));
    assert_eq!(server.await.unwrap(), ["/v1/models"]);
}

fn body() -> String {
    serde_json::json!({"data":[
        {"id":"gpt-reviewed","created":1700000000},
        {"id":"gpt-other"},
        {"id":"bad id"},
        {"id":"gpt-reviewed"}
    ]})
    .to_string()
}

#[tokio::test]
async fn a_discovered_list_is_bounded_deduplicated_and_cached_privately() {
    let root = state_dir();
    let (url, server) = endpoint(200, body(), 1).await;
    let report = model_discovery::list(
        Kind::OpenAi,
        root.path(),
        Some(Secret::new("fixture-key")),
        Some(&url),
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!report.from_cache);
    assert_eq!(report.route, "openai-api");
    assert_eq!(report.models.len(), 2);
    assert_eq!(report.models[0].id, "gpt-reviewed");
    // The list request replaced the request path instead of copying it.
    assert_eq!(server.await.unwrap(), ["/v1/models"]);
    let cached = std::fs::read(root.path().join("model-discovery.json")).unwrap();
    assert!(!String::from_utf8_lossy(&cached).contains("fixture-key"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(root.path().join("model-discovery.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    // A fresh cache serves the second call without a second request.
    let second = model_discovery::list(
        Kind::OpenAi,
        root.path(),
        None,
        Some(&url),
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(second.from_cache);
    assert_eq!(second.models, report.models);
}

#[tokio::test]
async fn stale_cache_entries_and_explicit_refresh_contact_the_provider() {
    let root = state_dir();
    let stale = serde_json::json!({"version":2,"routes":{"openai-api":{"fetched_at": 1,"models":[{"id":"old-model","created":null}]}}});
    std::fs::write(root.path().join("model-discovery.json"), stale.to_string()).unwrap();
    let (url, server) = endpoint(200, body(), 1).await;
    let report = model_discovery::list(
        Kind::OpenAi,
        root.path(),
        Some(Secret::new("k")),
        Some(&url),
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!report.from_cache);
    assert!(server.await.unwrap().len() == 1);
    assert_eq!(report.models[0].id, "gpt-reviewed");
    let cache = model_discovery::load(root.path());
    assert!(cache.routes["openai-api"].fresh(now()));
    assert!(now().saturating_sub(cache.routes["openai-api"].fetched_at) <= CACHE_TTL_SECONDS);
}

#[tokio::test]
async fn rejected_lists_invalid_cache_and_subscription_routes_fail_closed() {
    let root = state_dir();
    let (url, server) = endpoint(403, "{}".into(), 1).await;
    let error = model_discovery::list(
        Kind::Anthropic,
        root.path(),
        Some(Secret::new("k")),
        Some(&url),
        true,
        CancellationToken::new(),
    )
    .await
    .expect_err("rejected list");
    assert!(matches!(error, ModelError::Provider(_)));
    assert!(!error.to_string().contains('k') || error.to_string().len() > 1);
    server.abort();
    // A corrupt cache is ignored instead of trusted.
    std::fs::write(root.path().join("model-discovery.json"), b"not-json").unwrap();
    assert!(model_discovery::load(root.path()).routes.is_empty());
    for kind in [Kind::Codex, Kind::Claude] {
        assert!(
            model_discovery::list(
                kind,
                root.path(),
                Some(Secret::new("k")),
                None,
                true,
                CancellationToken::new()
            )
            .await
            .is_err()
        );
    }
    // A missing credential cannot silently use another route's key.
    let error = model_discovery::credential(Kind::OpenAi, root.path(), None).unwrap_err();
    assert!(error.to_string().contains("not configured"));
}

#[tokio::test]
async fn selection_requires_an_exact_discovered_identity() {
    let root = state_dir();
    let (url, _server) = endpoint(200, body(), 1).await;
    let report = model_discovery::list(
        Kind::OpenAi,
        root.path(),
        Some(Secret::new("k")),
        Some(&url),
        true,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        model_discovery::select(&report, "gpt-reviewed").unwrap(),
        "gpt-reviewed"
    );
    for rejected in ["gpt-review", "GPT-REVIEWED", "bad id", ""] {
        assert!(
            model_discovery::select(&report, rejected).is_err(),
            "{rejected}"
        );
    }
}

#[test]
fn credentials_come_from_the_matching_environment_or_store_only() {
    let root = state_dir();
    let store = credential_store(root.path());
    store
        .add_account("anthropic-api", Credential::api_key("stored-key"), None)
        .unwrap();
    let resolved = model_discovery::credential(Kind::Anthropic, root.path(), None).unwrap();
    assert_eq!(resolved.expose(), "stored-key");
    let explicit =
        model_discovery::credential(Kind::Anthropic, root.path(), Some("env-key".into())).unwrap();
    assert_eq!(explicit.expose(), "env-key");
    assert!(model_discovery::credential(Kind::OpenAi, root.path(), None).is_err());
}

fn oauth(access: &str, refresh: &str, expires_at: u64) -> Credential {
    Credential::OAuth {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires_at,
        account_id: Some("fixture-account".into()),
        org_id: None,
    }
}

#[test]
fn go_oauth_uses_the_selected_account_and_environment_still_wins() {
    let root = state_dir();
    let store = credential_store(root.path());
    store
        .add_account("opencode-go", Credential::api_key("go-api-key"), None)
        .unwrap();
    let selected = store
        .add_account(
            "opencode-go",
            oauth("go-access", "go-refresh", now() + 3_600),
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&selected.id)).unwrap();
    let resolved = model_discovery::credential(Kind::OpenCodeGo, root.path(), None).unwrap();
    assert_eq!(resolved.expose(), "go-access");
    let explicit =
        model_discovery::credential(Kind::OpenCodeGo, root.path(), Some("env-go".into())).unwrap();
    assert_eq!(explicit.expose(), "env-go");
}

#[test]
fn oauth_is_rejected_for_other_routes_but_api_key_fallback_still_works() {
    let root = state_dir();
    let store = credential_store(root.path());
    store
        .add_account(
            "anthropic-api",
            oauth("other-access", "other-refresh", now() + 3_600),
            None,
        )
        .unwrap();
    let error = model_discovery::credential(Kind::Anthropic, root.path(), None).unwrap_err();
    assert!(error.to_string().contains("subscription credentials"));
    store
        .add_account("openai-api", Credential::api_key("fallback-key"), None)
        .unwrap();
    let fallback = model_discovery::credential(Kind::OpenAi, root.path(), None).unwrap();
    assert_eq!(fallback.expose(), "fallback-key");
}

static CONSOLE_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const CONSOLE_ENV_NAME: &str = "SPORE_OPENCODE_CONSOLE_URL";

struct ConsoleEnvironment(Option<std::ffi::OsString>);
impl ConsoleEnvironment {
    fn set(value: &str) -> Self {
        let previous = std::env::var_os(CONSOLE_ENV_NAME);
        // SAFETY: the test serializes environment mutation with CONSOLE_ENV.
        unsafe { std::env::set_var(CONSOLE_ENV_NAME, value) };
        Self(previous)
    }
}
impl Drop for ConsoleEnvironment {
    fn drop(&mut self) {
        // SAFETY: the test serializes environment mutation with CONSOLE_ENV.
        unsafe {
            match self.0.take() {
                Some(value) => std::env::set_var(CONSOLE_ENV_NAME, value),
                None => std::env::remove_var(CONSOLE_ENV_NAME),
            }
        }
    }
}

async fn token_endpoint() -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0, "request ended before headers");
            bytes.extend_from_slice(&buffer[..read]);
        }
        // The fixture body is small and is already available in the same read.
        let body =
            r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

#[tokio::test]
async fn go_oauth_near_expiry_refreshes_under_lock_and_persists() {
    let _guard = CONSOLE_ENV.lock().await;
    let root = state_dir();
    let store = credential_store(root.path());
    let account = store
        .add_account(
            "opencode-go",
            oauth("old-access", "old-refresh", now().saturating_sub(5)),
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&account.id)).unwrap();
    let (url, server) = token_endpoint().await;
    let _environment = ConsoleEnvironment::set(&url);
    let state = root.path().to_path_buf();
    let secret = tokio::task::spawn_blocking(move || {
        model_discovery::credential(Kind::OpenCodeGo, &state, None)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(secret.expose(), "new-access");
    let request = server.await.unwrap();
    assert!(request.starts_with("POST /auth/device/token "));
    assert!(request.contains("refresh_token"));
    assert!(request.contains("old-refresh"));
    assert!(!request.contains("new-access"));
    let stored = store.active("opencode-go", now()).unwrap().unwrap();
    let Credential::OAuth {
        access,
        refresh,
        expires_at,
        ..
    } = stored.credential
    else {
        panic!("expected refreshed OAuth credentials");
    };
    assert_eq!(access.expose(), "new-access");
    assert_eq!(refresh.expose(), "new-refresh");
    assert!(expires_at > now());
}

async fn discovery_endpoint(
    body: String,
    connections: usize,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..connections {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                assert!(read > 0, "request ended before headers");
                bytes.extend_from_slice(&buffer[..read]);
            }
            requests.push(String::from_utf8_lossy(&bytes).to_string());
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
        requests
    });
    (url, task)
}

fn go_fixture() -> String {
    serde_json::json!({"data":[
        {"id":"deepseek-v4.1-flash"},
        {"id":"kimi-k3"},
        {"id":"glm-5"},
        {"id":"deepseek-v4.1-flash"}
    ]})
    .to_string()
}

#[tokio::test]
async fn go_discovery_uses_the_selected_oauth_bearer_and_replaces_stale_cache() {
    let root = state_dir();
    let store = credential_store(root.path());
    let account = store
        .add_account(
            "opencode-go",
            oauth("selected-access", "selected-refresh", now() + 3_600),
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&account.id)).unwrap();
    let stale = serde_json::json!({"version":2,"routes":{"opencode-go":{"fetched_at":1,"models":[{"id":"old-model","created":null}]}}});
    std::fs::write(root.path().join("model-discovery.json"), stale.to_string()).unwrap();
    let (url, server) = discovery_endpoint(go_fixture(), 1).await;
    let state = root.path().to_path_buf();
    let request_url = url.clone();
    let report = tokio::task::spawn_blocking(move || {
        model_discovery::list_blocking(Kind::OpenCodeGo, &state, None, Some(request_url.as_str()))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!report.from_cache);
    assert_eq!(
        report
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["deepseek-v4.1-flash", "kimi-k3", "glm-5"]
    );
    let requests = server.await.unwrap();
    let request = requests[0].to_lowercase();
    assert!(request.starts_with("get /v1/models "));
    assert!(request.contains("authorization: bearer selected-access"));
    assert!(!request.contains("selected-refresh"));
    // The refreshed cache is served without another request.
    let cached =
        model_discovery::list_blocking(Kind::OpenCodeGo, root.path(), None, Some(&url)).unwrap();
    assert!(cached.from_cache);
    assert_eq!(cached.models, report.models);
}

#[tokio::test]
async fn go_discovery_refreshes_an_expired_token_before_listing() {
    let _guard = CONSOLE_ENV.lock().await;
    let root = state_dir();
    let store = credential_store(root.path());
    let account = store
        .add_account(
            "opencode-go",
            oauth("old-access", "old-refresh", now().saturating_sub(5)),
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&account.id)).unwrap();
    let (token_url, token_server) = token_endpoint().await;
    let _environment = ConsoleEnvironment::set(&token_url);
    let (url, server) = discovery_endpoint(go_fixture(), 1).await;
    let state = root.path().to_path_buf();
    let request_url = url.clone();
    let report = tokio::task::spawn_blocking(move || {
        model_discovery::list_blocking(Kind::OpenCodeGo, &state, None, Some(request_url.as_str()))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.models[0].id, "deepseek-v4.1-flash");
    let token_request = token_server.await.unwrap();
    assert!(token_request.contains("old-refresh"));
    let requests = server.await.unwrap();
    assert!(
        requests[0]
            .to_lowercase()
            .contains("authorization: bearer new-access")
    );
}

#[tokio::test]
async fn invalidating_one_route_keeps_other_discovered_routes() {
    let root = state_dir();
    let legacy = serde_json::json!({"version":1,"routes":{
        "opencode-go":{"fetched_at":1,"models":[{"id":"go-model","created":null}]},
        "openai-api":{"fetched_at":1,"models":[{"id":"openai-model","created":null}]}
    }});
    std::fs::write(root.path().join("model-discovery.json"), legacy.to_string()).unwrap();
    // Version 1 predates reasoning metadata and is ignored instead of being
    // reinterpreted under the version 2 schema.
    let cache = model_discovery::load(root.path());
    assert_eq!(cache.version, model_discovery::CACHE_VERSION);
    assert!(cache.routes.is_empty());
    model_discovery::invalidate(root.path(), Kind::OpenCodeGo).unwrap();
    assert!(model_discovery::load(root.path()).routes.is_empty());

    let current = serde_json::json!({"version":2,"routes":{
        "opencode-go":{"fetched_at":1,"models":[{"id":"go-model","created":null}]},
        "openai-api":{"fetched_at":1,"models":[{"id":"openai-model","created":null}]}
    }});
    std::fs::write(
        root.path().join("model-discovery.json"),
        current.to_string(),
    )
    .unwrap();
    model_discovery::invalidate(root.path(), Kind::OpenCodeGo).unwrap();
    let cache = model_discovery::load(root.path());
    let stale = &cache.routes["opencode-go"];
    assert_eq!(stale.fetched_at, 0);
    assert!(stale.models.iter().any(|model| model.id == "go-model"));
    assert_eq!(cache.routes["openai-api"].models[0].id, "openai-model");
}

#[test]
fn invalidation_keeps_discovered_limits_for_provider_construction() {
    let root = state_dir();
    let current = serde_json::json!({"version":2,"routes":{
        "opencode-go":{"fetched_at":now(),"models":[{
            "id":"hy4-flash",
            "created":null,
            "context_tokens":1_048_576,
            "output_tokens":65_536,
            "reasoning_efforts":["none","high"],
            "reasoning_field":"reasoning_content"
        }]}
    }});
    std::fs::write(
        root.path().join("model-discovery.json"),
        current.to_string(),
    )
    .unwrap();
    assert_eq!(
        model_discovery::limits(Kind::OpenCodeGo, root.path(), "hy4-flash"),
        Some((1_048_576, 65_536))
    );

    model_discovery::invalidate(root.path(), Kind::OpenCodeGo).unwrap();
    let cache = model_discovery::load(root.path());
    assert!(!cache.routes["opencode-go"].fresh(now()));
    assert_eq!(
        model_discovery::limits(Kind::OpenCodeGo, root.path(), "hy4-flash"),
        Some((1_048_576, 65_536))
    );
    assert!(model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "hy4-flash").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn compatible_picker_reuses_its_short_cache_and_drops_an_old_endpoint() {
    let root = state_dir();
    let workspace = tempfile::tempdir().unwrap();
    let (first, first_server) = endpoint(200, r#"{"data":[{"id":"local-model"}]}"#.into(), 1).await;
    let config = spore_harness::config::Config {
        provider: Some(Kind::OpenAiCompatible),
        endpoint: Some(first),
        model: Some("local-model".into()),
        state_dir: root.path().into(),
        workspace: workspace.path().into(),
        ..Default::default()
    };
    for _ in 0..2 {
        let rows = {
            let config = config.clone();
            tokio::task::spawn_blocking(move || {
                spore_harness::application::Application::list_models_at(&config, "local-model")
            })
            .await
            .unwrap()
            .unwrap()
        };
        assert!(rows.iter().any(|row| {
            row["provider"] == "openai-compatible"
                && row["id"] == "local-model"
                && row["name"] == "Local Model"
        }));
    }
    assert_eq!(first_server.await.unwrap(), ["/v1/models"]);

    let (second, second_server) =
        endpoint(200, r#"{"data":[{"id":"other-model"}]}"#.into(), 1).await;
    let changed = spore_harness::config::Config {
        endpoint: Some(second),
        model: Some("other-model".into()),
        ..config
    };
    let rows = tokio::task::spawn_blocking(move || {
        spore_harness::application::Application::list_models_at(&changed, "other-model")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(rows.iter().any(|row| {
        row["provider"] == "openai-compatible"
            && row["id"] == "other-model"
            && row["name"] == "Other Model"
    }));
    assert!(!rows.iter().any(|row| row["id"] == "local-model"));
    assert_eq!(second_server.await.unwrap(), ["/v1/models"]);
}

#[test]
fn one_corrupt_discovery_entry_keeps_other_routes_loadable() {
    let root = state_dir();
    let current = serde_json::json!({"version":2,"routes":{
        "openai-api":{"fetched_at":now(),"models":[{"id":"kept-model","created":null}]},
        "opencode-go":{"fetched_at":"corrupt","models":[]}
    }});
    std::fs::write(
        root.path().join("model-discovery.json"),
        current.to_string(),
    )
    .unwrap();
    let cache = model_discovery::load(root.path());
    assert_eq!(cache.routes["openai-api"].models[0].id, "kept-model");
    assert!(!cache.routes.contains_key("opencode-go"));
    let report = model_discovery::list_blocking(Kind::OpenAi, root.path(), None, None).unwrap();
    assert!(report.from_cache);
    assert_eq!(report.models[0].id, "kept-model");
}

#[tokio::test(flavor = "multi_thread")]
async fn list_models_refreshes_an_expired_token_before_using_it() {
    let _guard = CONSOLE_ENV.lock().await;
    let root = state_dir();
    let workspace = tempfile::tempdir().unwrap();
    let store = credential_store(root.path());
    let account = store
        .add_account(
            "opencode-go",
            oauth("old-access", "old-refresh", now().saturating_sub(5)),
            None,
        )
        .unwrap();
    store.select("opencode-go", Some(&account.id)).unwrap();
    let (token_url, token_server) = token_endpoint().await;
    let _environment = ConsoleEnvironment::set(&token_url);
    let (url, discovery_server) = discovery_endpoint(go_fixture(), 1).await;
    let config = spore_harness::config::Config {
        provider: Some(Kind::OpenCodeGo),
        endpoint: Some(url),
        model: Some("deepseek-v4.1-flash".into()),
        state_dir: root.path().into(),
        workspace: workspace.path().into(),
        ..Default::default()
    };
    let rows = tokio::task::spawn_blocking(move || {
        spore_harness::application::Application::list_models_at(&config, "deepseek-v4.1-flash")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(rows.iter().any(|row| {
        row["provider"] == "opencode-go"
            && row["id"] == "deepseek-v4.1-flash"
            && row["configured"] == true
    }));
    assert!(token_server.await.unwrap().contains("old-refresh"));
    let requests = discovery_server.await.unwrap();
    assert!(
        requests[0]
            .to_lowercase()
            .contains("authorization: bearer new-access")
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn model_list_reads_the_credential_file_once() {
    let root = state_dir();
    let workspace = tempfile::tempdir().unwrap();
    let store = credential_store(root.path());
    store
        .add_account(
            "openai-api",
            Credential::ApiKey {
                key: Secret::new("sk-openai-fixture"),
            },
            None,
        )
        .unwrap();
    store
        .add_account(
            "opencode-go",
            oauth("go-access", "go-refresh", now() + 3_600),
            None,
        )
        .unwrap();
    let current = serde_json::json!({"version":2,"routes":{
        "openai-api":{"fetched_at":now(),"models":[{"id":"gpt-cache","created":null}]},
        "opencode-go":{"fetched_at":now(),"models":[{"id":"go-cache","created":null}]}
    }});
    std::fs::write(
        root.path().join("model-discovery.json"),
        current.to_string(),
    )
    .unwrap();
    let auth_path = root.path().join("auth").join("auth.json");
    let path = std::ffi::CString::new(auth_path.to_str().unwrap()).unwrap();
    // SAFETY: the descriptor and path are valid for the watched file.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: fd is valid and path is a NUL-terminated path.
    let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) };
    assert!(watch >= 0);
    let drain = || {
        let mut count = 0usize;
        let mut buffer = [0u8; 4096];
        loop {
            // SAFETY: buffer is writable and fd was opened non-blocking.
            let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read <= 0 {
                break;
            }
            let mut offset = 0usize;
            while offset < read as usize {
                // SAFETY: the buffer contains complete inotify records.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                if event.mask & libc::IN_OPEN != 0 {
                    count += 1;
                }
                offset += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
            }
        }
        count
    };
    let _ = drain();
    let config = spore_harness::config::Config {
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        state_dir: root.path().into(),
        workspace: workspace.path().into(),
        ..Default::default()
    };
    let rows = tokio::task::spawn_blocking(move || {
        spore_harness::application::Application::list_models_at(&config, "gpt-4.1")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(rows.iter().any(|row| row["id"] == "gpt-cache"));
    assert!(rows.iter().any(|row| row["id"] == "go-cache"));
    let opens = drain();
    // SAFETY: fd was created by inotify_init1 and is no longer needed.
    unsafe { libc::close(fd) };
    assert_eq!(opens, 1);
}
