//! A state snapshot must not wait for a compatible endpoint's model list.
use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, model_discovery};
use spore_models::http::Kind;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const AT_ONCE: Duration = Duration::from_secs(2);

enum Answer {
    Never,
    Error,
    Levels(&'static str, Duration),
}

/// A model list endpoint and the number of requests it received.
fn endpoint(answer: Answer) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let held: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { return };
            let _ = socket.read(&mut [0; 65536]);
            count.fetch_add(1, Ordering::SeqCst);
            let (status, body) = match &answer {
                Answer::Never => {
                    held.lock().unwrap().push(socket);
                    continue;
                }
                Answer::Error => ("500 Error", String::new()),
                Answer::Levels(level, delay) => {
                    std::thread::sleep(*delay);
                    let body = json!({"data":[{"id":"m","supported_reasoning_efforts":[level]}]});
                    ("200 OK", body.to_string())
                }
            };
            let _ = socket.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    (url, requests)
}

async fn open(root: &std::path::Path, url: &str) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(Kind::OpenAiCompatible),
        endpoint: Some(url.into()),
        model: Some("m".into()),
        ..Default::default()
    };
    Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap()
}

fn levels(app: &Application) -> Value {
    let started = Instant::now();
    let snapshot = app.snapshot();
    assert!(started.elapsed() < AT_ONCE, "{:?}", started.elapsed());
    snapshot["reasoning_efforts"].clone()
}

async fn wait_for(app: &Application, expected: &str) {
    for _ in 0..200 {
        if levels(app) == json!([expected]) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the background request did not provide {expected}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_endpoint_does_not_delay_the_first_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let (url, _) = endpoint(Answer::Never);
    let started = Instant::now();
    let mut app = open(root.path(), &url).await;
    assert_eq!(levels(&app), json!([]));
    assert!(started.elapsed() < Duration::from_secs(10));
    app.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_request_is_not_repeated_by_ten_snapshots() {
    let root = tempfile::tempdir().unwrap();
    let (url, requests) = endpoint(Answer::Error);
    let mut app = open(root.path(), &url).await;
    levels(&app);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = requests.load(Ordering::SeqCst);
    for _ in 0..10 {
        assert_eq!(levels(&app), json!([]));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(requests.load(Ordering::SeqCst), before);
    assert_eq!(before, 1);
    app.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_state_event_carries_the_levels_and_a_new_endpoint_drops_them() {
    let root = tempfile::tempdir().unwrap();
    let (url, _) = endpoint(Answer::Levels("low", Duration::from_millis(500)));
    let app = open(root.path(), &url).await;
    let (client, server) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server);
    let server = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n",
        )
        .await
        .unwrap();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("a state event with the levels")
            .unwrap()
            .unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["params"]["event"] == "state"
            && message
                .to_string()
                .contains(r#""reasoning_efforts":["low"]"#)
        {
            break;
        }
    }
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();

    // Another endpoint never answers, so the old levels must not appear.
    let (silent, _) = endpoint(Answer::Never);
    let mut app = open(root.path(), &silent).await;
    assert_eq!(levels(&app), json!([]));
    app.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_key_does_not_show_the_old_levels() {
    let root = tempfile::tempdir().unwrap();
    let (url, requests) = endpoint(Answer::Levels("high", Duration::ZERO));
    let mut app = open(root.path(), &url).await;
    wait_for(&app, "high").await;
    let seen = requests.load(Ordering::SeqCst);
    spore_harness::state::credential_store(&root.path().join("state"))
        .add_account(
            Kind::OpenAiCompatible.credential_id(),
            spore_models::auth::Credential::ApiKey {
                key: spore_models::auth::Secret::new("new-key"),
            },
            None,
        )
        .unwrap();
    assert_eq!(levels(&app), json!([]));
    wait_for(&app, "high").await;
    assert!(requests.load(Ordering::SeqCst) > seen);
    assert!(model_discovery::compatible_changes().has_changed().is_ok());
    app.shutdown().await.unwrap();
}
