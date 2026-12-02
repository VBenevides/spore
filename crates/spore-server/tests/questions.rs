use serde_json::{Value, json};
use spore_agent::Tool;
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn send_request(write: &mut Writer, request: &Value) {
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
}

/// Wait for the next published question and return it.
async fn next_question(lines: &mut Lines) -> Value {
    loop {
        let event = next(lines).await;
        if event["params"]["event"] == "question_state"
            && event["params"]["data"]["question"].is_object()
        {
            return event["params"]["data"]["question"].clone();
        }
    }
}

/// A forged answer with an extra approval field must fail as a bad request.
async fn reject_forged_answer(lines: &mut Lines, write: &mut Writer, params: &Value) {
    let mut forged = params.clone();
    forged["approve"] = json!(true);
    let request = json!({"jsonrpc":"2.0","id":"forged","method":"answer_question","params":forged});
    send_request(write, &request).await;
    loop {
        let value = next(lines).await;
        if value.get("error").is_some() {
            assert!(value["id"].is_null());
            assert_eq!(value["error"]["code"], -32600);
            return;
        }
    }
}

/// The first answer succeeds and the duplicate fails.
async fn answer_twice(lines: &mut Lines, write: &mut Writer, params: &Value) {
    for id in ["answer", "duplicate"] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":"answer_question","params":params});
        send_request(write, &request).await;
        loop {
            let value = next(lines).await;
            if value["id"] == id {
                assert_eq!(value.get("error").is_some(), id == "duplicate");
                break;
            }
        }
    }
}

#[tokio::test]
async fn headless_questions_answer_once_and_disconnect_cancels_waiting_tools() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    // The default tool list already enables ask_user_question.
    assert!(config.tools.iter().any(|name| name == "ask_user_question"));
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let questions = app.questions();
    let env = app.environment.clone();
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
    write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n").await.unwrap();
    loop {
        if next(&mut lines).await["id"] == "init" {
            break;
        }
    }
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Choose","options":["one","two"]}),
            execution.as_ref(),
            CancellationToken::new(),
        )
        .await
    });
    let question = next_question(&mut lines).await;
    let params = json!({"question_id":question["id"],"session":question["session_id"],"selections":[1],"custom":null,"cancel":false});
    reject_forged_answer(&mut lines, &mut write, &params).await;
    answer_twice(&mut lines, &mut write, &params).await;
    let result: Value = serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
    assert_eq!(result["selected"], json!(["two"]));
    let tool = questions.clone();
    let pending = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Another","options":["one"]}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
    });
    next_question(&mut lines).await;
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
    assert!(pending.await.unwrap().is_err());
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
