use spore_models::{auth::Secret, http::*, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

async fn run(kind: Kind, body: String) -> Reply {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 65536];
        let _ = stream.read(&mut buffer).await;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let provider = HttpProvider::new(
        kind,
        "test",
        Secret::new("fixture"),
        Some(&url),
        Some("account".into()),
    )
    .unwrap();
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("read")].into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read".into(),
            parameters: serde_json::json!({"type":"object"}),
        }],
        max_output_tokens: 100,
    };
    let (tx, _rx) = mpsc::channel(16);
    provider
        .stream(request, tx, CancellationToken::new())
        .await
        .unwrap()
}
fn events(values: &[serde_json::Value]) -> String {
    values
        .iter()
        .map(|value| format!("data: {value}\r\n\r\n"))
        .collect()
}

#[tokio::test]
async fn claude_accumulates_tool_json_before_returning_it() {
    use serde_json::json;
    let body = events(&[
        json!({"type":"message_start","message":{"usage":{"input_tokens":5}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"one","name":"Read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"README.md\"}"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":12}}),
        json!({"type":"message_stop"}),
    ]);
    let reply = run(Kind::Claude, body).await;
    assert_eq!(reply.tool_calls[0].name, "read");
    assert_eq!(reply.tool_calls[0].arguments["path"], "README.md");
    assert_eq!(reply.usage.output_tokens, 12);
}

#[tokio::test]
async fn codex_preserves_completed_output_for_followup_requests() {
    use serde_json::json;
    let output = json!([{"type":"function_call","call_id":"call","name":"read","arguments":"{\"path\":\"README.md\"}"}]);
    let body = events(&[
        json!({"type":"response.completed","response":{"output":output,"usage":{"input_tokens":10,"output_tokens":2}}}),
    ]);
    let reply = run(Kind::Codex, body).await;
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.provider_data.unwrap(), output);
}
