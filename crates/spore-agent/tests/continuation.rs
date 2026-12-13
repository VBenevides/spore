use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{
    auth::Secret,
    http::{HttpProvider, Kind},
    *,
};
use spore_policy::{fake::FakeEnvironment, *};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        self.0.push(value);
        Ok(())
    }
}

struct ResponseSpec {
    status: u16,
    body: String,
    delay_ms: u64,
}

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    calls: Arc<AtomicUsize>,
}
impl Server {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn request_json(&self, index: usize) -> Value {
        let request = self.requests.lock().expect("request lock")[index].clone();
        let body = request
            .find("\r\n\r\n")
            .map(|offset| &request[offset + 4..])
            .unwrap_or_default();
        serde_json::from_str(body).expect("request body is JSON")
    }
}
fn stream(body: &str) -> ResponseSpec {
    ResponseSpec {
        status: 200,
        body: body.into(),
        delay_ms: 0,
    }
}
fn sse(events: &[&str]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}
async fn read_request(socket: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = socket.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(header_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..header_end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if buffer.len() >= header_end + 4 + length {
                break;
            }
        }
        if buffer.len() > 2 * 1024 * 1024 {
            break;
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}
async fn write_response(socket: &mut TcpStream, status: u16, body: &str) {
    let reason = if status == 200 { "OK" } else { "Error" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}
async fn serve(responses: Vec<ResponseSpec>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let recorded = requests.clone();
    let counted = calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            counted.fetch_add(1, Ordering::SeqCst);
            let request = read_request(&mut socket).await;
            recorded.lock().expect("request lock").push(request);
            let Some(spec) = queue.lock().expect("response lock").pop_front() else {
                write_response(&mut socket, 503, "script exhausted").await;
                continue;
            };
            if spec.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(spec.delay_ms)).await;
            }
            write_response(&mut socket, spec.status, &spec.body).await;
        }
    });
    Server {
        base: format!("http://{address}"),
        requests,
        calls,
    }
}

async fn run_agent(
    provider: Arc<dyn Provider>,
    tools: Vec<Arc<dyn Tool>>,
    cancel: CancellationToken,
) -> (Result<String, AgentError>, Memory, Vec<AgentEvent>) {
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    let mut history = Vec::new();
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel,
        )
        .await;
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result, store, events)
}
fn usage_totals(events: &[AgentEvent]) -> (u64, u64, u64, u64) {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Usage(usage) => Some(usage),
            _ => None,
        })
        .fold((0, 0, 0, 0), |total, usage| {
            (
                total.0.saturating_add(usage.input_tokens),
                total.1.saturating_add(usage.output_tokens),
                total.2.saturating_add(usage.cache_read_tokens),
                total.3.saturating_add(usage.cache_write_tokens),
            )
        })
}
fn usage_records(store: &Memory) -> (u64, u64, u64, u64) {
    store
        .0
        .iter()
        .filter(|record| record["type"] == "usage")
        .fold((0, 0, 0, 0), |total, record| {
            (
                total
                    .0
                    .saturating_add(record["usage"]["input_tokens"].as_u64().unwrap_or(0)),
                total
                    .1
                    .saturating_add(record["usage"]["output_tokens"].as_u64().unwrap_or(0)),
                total
                    .2
                    .saturating_add(record["usage"]["cache_read_tokens"].as_u64().unwrap_or(0)),
                total
                    .3
                    .saturating_add(record["usage"]["cache_write_tokens"].as_u64().unwrap_or(0)),
            )
        })
}
fn messages(store: &Memory, role: &str) -> Vec<String> {
    store
        .0
        .iter()
        .filter(|record| {
            record["type"] == "message" && record["message"]["role"].as_str() == Some(role)
        })
        .filter_map(|record| record["message"]["text"].as_str().map(str::to_owned))
        .collect()
}
fn truncated_records(store: &Memory) -> Vec<&Value> {
    store
        .0
        .iter()
        .filter(|record| record["type"] == "truncated")
        .collect()
}

struct CountTool(Arc<AtomicUsize>);
#[async_trait]
impl Tool for CountTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "count".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("done".into())
    }
}

#[tokio::test]
async fn openai_length_finish_gets_one_continuation_and_sums_usage() {
    let server = serve(vec![
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"Hello "},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
            "[DONE]",
        ])),
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"world"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, store, events) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert_eq!(result.unwrap(), "Hello world");
    assert_eq!(server.calls(), 2);
    let continuation = server.request_json(1);
    let continued_messages = continuation["messages"].as_array().unwrap();
    assert_eq!(
        continued_messages[continued_messages.len() - 2]["role"],
        "assistant"
    );
    assert_eq!(
        continued_messages[continued_messages.len() - 2]["content"],
        "Hello "
    );
    assert_eq!(
        continued_messages[continued_messages.len() - 1]["role"],
        "user"
    );
    assert!(
        continued_messages[continued_messages.len() - 1]["content"]
            .as_str()
            .unwrap()
            .contains("Continue exactly where")
    );
    assert_eq!(messages(&store, "user"), vec!["work"]);
    assert_eq!(messages(&store, "assistant"), vec!["Hello world"]);
    assert!(truncated_records(&store).is_empty());
    assert_eq!(usage_totals(&events), (17, 3, 0, 0));
    assert_eq!(usage_records(&store), (17, 3, 0, 0));
}

#[tokio::test]
async fn anthropic_max_tokens_gets_one_continuation() {
    let server = serve(vec![
        stream(&sse(&[
            r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":1}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Alpha"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":2}}"#,
            r#"{"type":"message_stop"}"#,
        ])),
        stream(&sse(&[
            r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":1}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" Beta"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
            r#"{"type":"message_stop"}"#,
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::Anthropic,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/messages")),
            None,
        )
        .unwrap(),
    );
    let (result, store, events) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert_eq!(result.unwrap(), "Alpha Beta");
    assert_eq!(server.calls(), 2);
    let continuation = server.request_json(1);
    let payload_messages = continuation["messages"].as_array().unwrap();
    assert_eq!(
        payload_messages[payload_messages.len() - 2]["role"],
        "assistant"
    );
    assert!(
        payload_messages[payload_messages.len() - 1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Continue exactly where")
    );
    assert_eq!(messages(&store, "assistant"), vec!["Alpha Beta"]);
    assert_eq!(usage_totals(&events), (10, 3, 2, 0));
    assert_eq!(usage_records(&store), (10, 3, 2, 0));
}

#[tokio::test]
async fn responses_max_output_tokens_gets_one_continuation() {
    let server = serve(vec![
        stream(&sse(&[
            r#"{"type":"response.output_text.delta","delta":"One"}"#,
            r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"One"}]}],"usage":{"input_tokens":4,"output_tokens":2}}}"#,
        ])),
        stream(&sse(&[
            r#"{"type":"response.output_text.delta","delta":" two"}"#,
            r#"{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":" two"}]}],"usage":{"input_tokens":6,"output_tokens":1}}}"#,
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/responses")),
            None,
        )
        .unwrap(),
    );
    let (result, store, events) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert_eq!(result.unwrap(), "One two");
    assert_eq!(server.calls(), 2);
    let continuation = server.request_json(1);
    let input = continuation["input"].as_array().unwrap();
    assert!(
        input.iter().any(|item| {
            item["role"] == "assistant" && item["content"][0]["text"] == json!("One")
        })
    );
    assert!(input.iter().any(|item| {
        item["role"] == "user"
            && item["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("Continue exactly where"))
    }));
    assert_eq!(messages(&store, "assistant"), vec!["One two"]);
    assert_eq!(usage_totals(&events), (10, 3, 0, 0));
    assert_eq!(usage_records(&store), (10, 3, 0, 0));
}

#[tokio::test]
async fn truncated_tool_call_is_rejected_without_text_continuation() {
    let count = Arc::new(AtomicUsize::new(0));
    let server = serve(vec![
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"plan","tool_calls":[{"index":0,"id":"call-1","function":{"name":"count","arguments":"{}"}}]},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"done"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, store, _) = run_agent(
        provider,
        vec![Arc::new(CountTool(count.clone()))],
        CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), "done");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(server.calls(), 2);
    let after_tool = server.request_json(1);
    assert!(
        !after_tool.to_string().contains("Continue exactly where"),
        "a truncated tool-call turn must not request text continuation"
    );
    assert!(
        after_tool["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "tool"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("arguments may be truncated"))
            })
    );
    assert_eq!(messages(&store, "assistant"), vec!["plan", "done"]);
    let truncated = truncated_records(&store);
    assert_eq!(truncated.len(), 1);
    assert_eq!(truncated[0]["continuations"], 0);
    assert_eq!(truncated[0]["exhausted"], false);
}

#[tokio::test]
async fn continuation_budget_stops_after_two_attempts() {
    let server = serve(vec![
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"a"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"b"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"c"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
            "[DONE]",
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, store, events) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert!(matches!(
        result,
        Err(spore_agent::AgentError::IncompleteResponse)
    ));
    assert!(events.iter().any(|event| matches!(event, AgentEvent::Finished { status, text, .. } if status == "failed" && text.contains("incomplete"))));
    assert_eq!(server.calls(), 3);
    assert_eq!(messages(&store, "assistant"), vec!["abc"]);
    let truncated = truncated_records(&store);
    assert_eq!(truncated.len(), 1);
    assert_eq!(truncated[0]["continuations"], 2);
    assert_eq!(truncated[0]["exhausted"], true);
}

#[tokio::test]
async fn repeated_or_empty_output_makes_no_progress() {
    let repeated = serve(vec![
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"same"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{}}"#,
            "[DONE]",
        ])),
        stream(&sse(&[
            r#"{"choices":[{"delta":{"content":"same"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{}}"#,
            "[DONE]",
        ])),
    ])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&repeated.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, store, _) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert!(matches!(
        result,
        Err(spore_agent::AgentError::IncompleteResponse)
    ));
    assert_eq!(repeated.calls(), 2);
    assert_eq!(messages(&store, "assistant"), vec!["same"]);
    let truncated = truncated_records(&store);
    assert_eq!(truncated[0]["continuations"], 1);
    assert_eq!(truncated[0]["exhausted"], true);

    let empty = serve(
        (0..3)
            .map(|_| {
                stream(&sse(&[
                    r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{}}"#,
                    "[DONE]",
                ]))
            })
            .collect(),
    )
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&empty.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, store, _) = run_agent(provider, vec![], CancellationToken::new()).await;
    assert!(matches!(
        result,
        Err(spore_agent::AgentError::Model(
            spore_models::ModelError::RetryExhausted { attempts: 3, .. }
        ))
    ));
    assert_eq!(empty.calls(), 3);
    assert!(messages(&store, "assistant").is_empty());
    assert!(truncated_records(&store).is_empty());
}

struct CancelOnFirst {
    calls: Arc<AtomicUsize>,
    cancel: CancellationToken,
}
#[async_trait]
impl Provider for CancelOnFirst {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        _: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.cancel.cancel();
        Ok(Reply {
            text: "partial".into(),
            stop_reason: "length".into(),
            truncated: true,
            usage: Usage {
                input_tokens: 3,
                output_tokens: 1,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

struct StreamingCancel;
#[async_trait]
impl Provider for StreamingCancel {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        _: Request,
        tx: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        tx.send(ModelEvent::TextDelta("partial answer".into()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        cancel.cancelled().await;
        Err(ModelError::Cancelled)
    }
}

#[tokio::test]
async fn cancellation_persists_partial_assistant_text() {
    let cancel = CancellationToken::new();
    let provider = Arc::new(StreamingCancel);
    let (result, store, _) = run_agent(provider, vec![], cancel).await;
    assert!(result.is_err());
    assert_eq!(messages(&store, "assistant"), vec!["partial answer"]);
}

#[tokio::test]
async fn cancellation_after_a_truncated_reply_does_not_start_a_continuation() {
    let cancel = CancellationToken::new();
    let provider = Arc::new(CancelOnFirst {
        calls: Arc::new(AtomicUsize::new(0)),
        cancel: cancel.clone(),
    });
    let calls = provider.calls.clone();
    let (result, store, events) = run_agent(provider, vec![], cancel).await;
    assert!(result.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(messages(&store, "assistant"), Vec::<String>::new());
    assert!(events.iter().any(
        |event| matches!(event, AgentEvent::Finished { status, .. } if status == "cancelled")
    ));
}

#[tokio::test]
async fn provider_error_bodies_are_not_exposed() {
    let server = serve(vec![ResponseSpec {
        status: 401,
        body: "sensitive continuation payload".into(),
        delay_ms: 0,
    }])
    .await;
    let provider = Arc::new(
        HttpProvider::new(
            Kind::OpenAi,
            "test-model",
            Secret::new("fake"),
            Some(&server.url("/v1/chat/completions")),
            None,
        )
        .unwrap(),
    );
    let (result, _, _) = run_agent(provider, vec![], CancellationToken::new()).await;
    let error = result.unwrap_err().to_string();
    assert!(!error.contains("sensitive continuation payload"));
}
