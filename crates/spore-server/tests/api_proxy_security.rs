use serde_json::json;
use spore_server::api_proxy::{self, Handler, Key, Limits, Listener};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn key(root: &std::path::Path) -> (Key, String) {
    let key = Key::load_or_create(root).unwrap();
    let text = std::fs::read_to_string(Key::path(root)).unwrap();
    (key, text)
}

#[tokio::test]
async fn authentication_origins_types_and_body_limits_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let (key, token) = key(root.path());
    let called = Arc::new(AtomicUsize::new(0));
    let count = called.clone();
    let handler: Handler = Arc::new(move |_, _, _| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { api_proxy::json_response(hyper::StatusCode::OK, json!({"ok":true})) })
    });
    let listener = Listener::start(
        0,
        key,
        handler,
        Limits {
            body_bytes: 32,
            ..Limits::default()
        },
    )
    .await
    .unwrap();
    let url = format!("http://127.0.0.1:{}/v1/messages", listener.port());
    let client = reqwest::Client::new();
    for auth in [None, Some("invalid")] {
        let mut request = client.post(&url).json(&json!({}));
        if let Some(auth) = auth {
            request = request.bearer_auth(auth);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 401);
        assert!(!response.text().await.unwrap().contains(&token));
    }
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .header("origin", "http://localhost")
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .header("sec-fetch-site", "same-origin")
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        415
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"text":"x".repeat(64)}))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(called.load(Ordering::SeqCst), 1);
    listener.stop().await;
}

#[tokio::test]
async fn timeouts_and_concurrency_are_bounded_and_stop_releases_port() {
    use tokio::io::AsyncWriteExt;
    let root = tempfile::tempdir().unwrap();
    let (key, token) = key(root.path());
    let handler: Handler = Arc::new(|_, _, _| Box::pin(std::future::pending()));
    let listener = Listener::start(
        0,
        key,
        handler,
        Limits {
            connections: 1,
            request_timeout: Duration::from_millis(100),
            header_timeout: Duration::from_secs(1),
            ..Limits::default()
        },
    )
    .await
    .unwrap();
    let port = listener.port();
    let mut held = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    held.write_all(format!("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}").as_bytes()).await.unwrap();
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/v1/messages"))
        .bearer_auth(&token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), held.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).starts_with("HTTP/1.1 504"));
    listener.stop().await;
    assert!(
        tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .is_ok()
    );
}

#[test]
fn key_is_private_persistent_and_not_a_provider_credential() {
    let root = tempfile::tempdir().unwrap();
    let (_, before) = key(root.path());
    let (_, after) = key(root.path());
    assert_eq!(before, after);
    assert_eq!(before.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = Key::path(root.path());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Key::load_or_create(root.path()).is_err());
    }
}

#[cfg(unix)]
#[test]
fn key_symlinks_are_rejected_without_changing_the_target() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "private").unwrap();
    spore_harness::state::ensure_private_dir(&root.path().join("auth")).unwrap();
    std::os::unix::fs::symlink(outside.path(), Key::path(root.path())).unwrap();
    assert!(Key::load_or_create(root.path()).is_err());
    assert_eq!(std::fs::read_to_string(outside.path()).unwrap(), "private");
}

#[tokio::test]
async fn stop_cancels_an_active_request_and_releases_the_port() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = tempfile::tempdir().unwrap();
    let (key, token) = key(root.path());
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let handler: Handler = Arc::new(move |_, _, _| {
        signal.notify_one();
        Box::pin(std::future::pending())
    });
    let listener = Listener::start(0, key, handler, Limits::default())
        .await
        .unwrap();
    let port = listener.port();
    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    client.write_all(format!("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}").as_bytes()).await.unwrap();
    started.notified().await;
    tokio::time::timeout(Duration::from_secs(2), listener.stop())
        .await
        .unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn either_credential_header_works_on_every_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let (key, token) = key(root.path());
    let handler: Handler = Arc::new(|_, _, _| {
        Box::pin(async { api_proxy::json_response(hyper::StatusCode::OK, json!({"ok":true})) })
    });
    let listener = Listener::start(0, key, handler, Limits::default())
        .await
        .unwrap();
    let client = reqwest::Client::new();
    for path in ["/v1/chat/completions", "/v1/responses", "/v1/messages"] {
        let url = format!("http://127.0.0.1:{}{path}", listener.port());
        let by_api_key = client
            .post(&url)
            .header("x-api-key", &token)
            .json(&json!({}));
        assert_eq!(by_api_key.send().await.unwrap().status(), 200, "{path}");
        let by_bearer = client.post(&url).bearer_auth(&token).json(&json!({}));
        assert_eq!(by_bearer.send().await.unwrap().status(), 200, "{path}");
        let both_same = client
            .post(&url)
            .bearer_auth(&token)
            .header("x-api-key", &token)
            .json(&json!({}));
        assert_eq!(both_same.send().await.unwrap().status(), 200, "{path}");
        let both_different = client
            .post(&url)
            .bearer_auth(&token)
            .header("x-api-key", "0000")
            .json(&json!({}));
        assert_eq!(both_different.send().await.unwrap().status(), 401, "{path}");
        let repeated = client
            .post(&url)
            .header("x-api-key", &token)
            .header("x-api-key", &token)
            .json(&json!({}));
        assert_eq!(repeated.send().await.unwrap().status(), 401, "{path}");
        let missing = client.post(&url).json(&json!({}));
        let response = missing.send().await.unwrap();
        assert_eq!(response.status(), 401, "{path}");
        assert!(!response.text().await.unwrap().contains(&token));
    }
    listener.stop().await;
}

#[tokio::test]
async fn models_requires_the_key_and_refuses_a_body_or_a_wrong_method() {
    let root = tempfile::tempdir().unwrap();
    let (key, token) = key(root.path());
    let handler: Handler = Arc::new(|_, _, _| {
        Box::pin(async { api_proxy::json_response(hyper::StatusCode::OK, json!({"ok":true})) })
    });
    let listener = Listener::start(0, key, handler, Limits::default())
        .await
        .unwrap();
    let url = format!("http://127.0.0.1:{}/v1/models", listener.port());
    let client = reqwest::Client::new();
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&url)
            .header("x-api-key", &token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(&token)
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .put(&url)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    listener.stop().await;
}
