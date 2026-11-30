use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_policy::Mode;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn rpc_steering_is_scoped_idempotent_and_applies_after_the_running_tool() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    use spore_models::{Reply, ToolCall, scripted::Step};
    let steps = vec![
        Step {
            reply: Reply {
                text: "working".into(),
                tool_calls: vec![ToolCall {
                    id: "one".into(),
                    name: "bash".into(),
                    arguments: json!({"command":"while [ ! -e release ]; do sleep .01; done; printf done","timeout_ms":3000}),
                }],
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "final".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let config = Config {
        workspace: work.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        mode: Mode::Act,
        script: Some(script),
        ..Default::default()
    };
    let app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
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
    for (id, method, params) in [
        ("init", "initialize", json!({"version":1})),
        ("prompt", "prompt", json!({"text":"work"})),
    ] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let response = next(&mut lines).await;
            if response["id"] == id {
                assert!(response.get("error").is_none());
                break;
            }
        }
    }
    let turn = loop {
        let event = next(&mut lines).await;
        if event["params"]["event"] == "tool_started" {
            break event["params"]["turn_id"].as_str().unwrap().to_owned();
        }
    };
    let mut admitted = None;
    for (id, selected, text, error) in [
        ("wrong", "other", "Keep interface", true),
        ("one", session.as_str(), "Keep interface", false),
        ("duplicate", session.as_str(), "Keep interface", false),
        ("changed", session.as_str(), "Different text", true),
    ] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":"steer","params":{"session":selected,"turn_id":turn,"id":"steering-one","text":text}});
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let response = next(&mut lines).await;
            assert_ne!(response["params"]["event"], "steering_applied");
            if response["id"] == id {
                assert_eq!(response.get("error").is_some(), error);
                if id == "one" {
                    admitted = Some(response["result"].clone());
                }
                break;
            }
        }
    }
    assert_eq!(
        admitted,
        Some(json!({"id":"steering-one","queued":true,"applied":false})),
        "the steer response must match the TUI Pending::Steer shape"
    );
    std::fs::write(work.join("release"), "").unwrap();
    let mut applied = 0;
    let mut outcome = false;
    loop {
        let event = next(&mut lines).await;
        match event["params"]["event"].as_str() {
            Some("tool_finished") => outcome = true,
            Some("steering_applied") => {
                assert!(outcome);
                applied += 1;
            }
            Some("turn_finished") => break,
            _ => {}
        }
    }
    assert_eq!(applied, 1);
    let request = json!({"jsonrpc":"2.0","id":"late","method":"steer","params":{"session":session,"turn_id":turn,"id":"late","text":"late"}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let response = next(&mut lines).await;
        if response["id"] == "late" {
            assert!(response.get("error").is_some());
            break;
        }
    }
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    assert_eq!(
        resumed
            .display_records()
            .iter()
            .filter(|record| record["type"] == "steering")
            .count(),
        1
    );
    assert_eq!(resumed.snapshot()["page_count"], 1);
    assert!(
        resumed.snapshot()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user"
                && message["text"].as_str().unwrap().contains("Keep interface"))
    );
    resumed.shutdown().await.unwrap();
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
