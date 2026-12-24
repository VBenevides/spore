use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn detached_page_can_be_read_before_the_first_model_delta() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&[spore_models::scripted::Step {
            delay_ms: 1500,
            deltas: vec!["streaming ".into(), "answer".into()],
            reply: spore_models::Reply {
                text: "streaming answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    let app = Application::open(
        Config {
            workspace: work,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    for request in [
        json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"btw","method":"btw","params":{"text":"a slow question"}}),
    ] {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let value = next(&mut lines).await;
            if value["id"] == request["id"] {
                assert!(value.get("error").is_none(), "{value}");
                if value["id"] == "btw" {
                    let session = value["result"]["session"].as_str().unwrap().to_owned();
                    let page = loop {
                        let frame = next(&mut lines).await;
                        assert_ne!(frame["params"]["event"], "text_delta");
                        if frame["params"]["event"] == "page_state" {
                            break frame;
                        }
                    };
                    let request = json!({"jsonrpc":"2.0","id":"page","method":"read_interaction","params":{"session":session,"index":page["params"]["data"]["page"]["index"],"direction":0,"offset":0,"tail":true}});
                    write
                        .write_all(format!("{request}\n").as_bytes())
                        .await
                        .unwrap();
                    loop {
                        let frame = next(&mut lines).await;
                        assert_ne!(frame["params"]["event"], "turn_finished");
                        if frame["id"] == "page" {
                            assert!(
                                frame["result"]["text"]
                                    .as_str()
                                    .unwrap()
                                    .contains("a slow question"),
                                "{frame}"
                            );
                            break;
                        }
                    }
                }
                break;
            }
        }
    }
    let mut text = String::new();
    loop {
        let frame = next(&mut lines).await;
        if frame["params"]["event"] == "text_delta" {
            text.push_str(frame["params"]["data"]["text"].as_str().unwrap());
        }
        if frame["params"]["event"] == "turn_finished" {
            assert_eq!(text, "streaming answer");
            break;
        }
    }
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\",\"params\":null}\n",
        )
        .await
        .unwrap();
    drop(write);
    while lines.next_line().await.unwrap().is_some() {}
    task.await.unwrap().unwrap();
}

async fn next(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    serde_json::from_str(
        &tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}
