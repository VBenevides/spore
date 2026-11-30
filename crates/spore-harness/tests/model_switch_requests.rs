//! Assert the HTTP payload, not just retained history, after replacing a model.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{application::Application, config::Config, sessions::Session, state};
use spore_models::{Message, auth::Credential, http::Kind};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

async fn exchange(checkpoint: bool) -> Duration {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (captured, mut requests) = mpsc::channel(2);
    let server = tokio::spawn(async move {
        for reply in ["first reply", "second reply"] {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            let body_start;
            let body_len;
            loop {
                let read = socket.read(&mut buffer).await.unwrap();
                assert!(read > 0 && bytes.len() < 1024 * 1024);
                bytes.extend_from_slice(&buffer[..read]);
                if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    body_start = end + 4;
                    let headers = std::str::from_utf8(&bytes[..end]).unwrap();
                    body_len = headers
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    assert!(body_len < 1024 * 1024);
                    break;
                }
            }
            while bytes.len() < body_start + body_len {
                let read = socket.read(&mut buffer).await.unwrap();
                assert!(read > 0);
                bytes.extend_from_slice(&buffer[..read]);
            }
            let body: Value =
                serde_json::from_slice(&bytes[body_start..body_start + body_len]).unwrap();
            captured.send(body).await.unwrap();
            let event = json!({"choices":[{"delta":{"content":reply},"finish_reason":"stop"}],"usage":{"prompt_tokens":30,"completion_tokens":3}});
            let payload = format!("data: {event}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider: Some(Kind::OpenCodeGo),
        model: Some("route-one".into()),
        endpoint: Some(endpoint),
        tools: vec!["read".into()],
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    state::credential_store(&config.state_dir)
        .add_account("opencode-go", Credential::api_key("local-test-key"), None)
        .unwrap();
    let id = "model-switch-http";
    let path = state::session_path(&config.state_dir, id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let mut journal = Session::open(&path).unwrap();
    journal
        .append(json!({"type":"session","page_context_version":1,"workspace":config.workspace}))
        .unwrap();
    for message in [
        Message::user("Original constraint: preserve the blue widget."),
        Message::assistant_text("Acknowledged blue widget."),
        Message::user("Current task: keep the requested shape."),
    ] {
        journal
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    if checkpoint {
        journal.append(json!({"type":"context_checkpoint","through":2,"active_from":4,"summary":"Original constraint: preserve the blue widget."})).unwrap();
    }
    journal
        .append(json!({"type":"model","provider":"opencode-go","model":"route-one","pinned":false}))
        .unwrap();
    drop(journal);
    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(id))
        .await
        .unwrap();
    let (events, mut receiver) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while receiver.recv().await.is_some() {} });
    tokio::time::timeout(
        Duration::from_secs(10),
        app.prompt("Before switch", events.clone(), CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    let first = requests.recv().await.unwrap();
    let started = Instant::now();
    app.select_model("opencode-go", "route-two").unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        app.prompt("After switch", events.clone(), CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    let elapsed = started.elapsed();
    let second = requests.recv().await.unwrap();
    server.await.unwrap();
    assert_eq!(first["model"], "route-one");
    assert_eq!(second["model"], "route-two");
    let messages = second["messages"].as_array().unwrap();
    let original = first["messages"].as_array().unwrap();
    assert_eq!(
        &messages[..original.len()],
        original.as_slice(),
        "all previously sent context must survive the switch"
    );
    let all = serde_json::to_string(messages).unwrap();
    for expected in [
        "Original constraint: preserve the blue widget.",
        "Current task: keep the requested shape.",
        "Before switch",
        "first reply",
        "After switch",
    ] {
        assert!(all.contains(expected), "missing {expected}: {all}");
    }
    if checkpoint {
        assert!(
            !all.contains("Acknowledged blue widget."),
            "archived raw history must not replace the summary"
        );
    }
    assert_eq!(app.snapshot()["session"], id);
    drop(events);
    drain.await.unwrap();
    elapsed
}

#[tokio::test]
async fn replacement_model_receives_prior_messages_and_checkpoint_summary() {
    for checkpoint in [false, true] {
        exchange(checkpoint).await;
    }
}

#[tokio::test]
#[ignore = "manual release-mode local HTTP model-switch benchmark"]
async fn model_switch_roundtrip_benchmark() {
    for checkpoint in [false, true] {
        let mut times = Vec::new();
        for iteration in 0..12 {
            let elapsed = exchange(checkpoint).await;
            if iteration >= 2 {
                times.push(black_box(elapsed));
            }
        }
        times.sort_unstable();
        println!(
            "model_switch checkpoint={checkpoint} samples=10 median_ms={:.3} p95_ms={:.3}",
            times[5].as_secs_f64() * 1000.0,
            times[9].as_secs_f64() * 1000.0
        );
    }
}
