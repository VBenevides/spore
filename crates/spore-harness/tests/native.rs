use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{
    ContextPass,
    native::{Composition, Source},
};
use spore_harness::{config::Config, native};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, ReasoningEffort, Reply, Request, Usage,
    auth::Secret, http::Kind,
};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;
fn composition() -> Composition {
    Composition {
        preset: Source::Pi,
        ..Default::default()
    }
}
struct Summary(Mutex<Vec<Request>>);
#[async_trait]
impl Provider for Summary {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.0.lock().unwrap().push(request);
        Ok(Reply {
            text: "A compact offline summary.".into(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}
#[tokio::test]
async fn rewrite_prompt_uses_spore_identity_and_docs_without_spore_workflow_or_adhd() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        mode: spore_policy::Mode::Act,
        delegation_enabled: false,
        agent_backend: composition(),
        ..Default::default()
    };
    let expected = native::full_prompt(&config).unwrap();
    let actual = spore_harness::prompt::system(&config).unwrap();
    assert_eq!(actual, expected);
    assert!(!actual.contains("ADHD-friendly"));
    assert!(!actual.contains("<long-running-work>"));
    assert!(actual.starts_with("You are Spore,"));
    assert!(actual.contains("Spore documentation"));
    assert!(actual.contains("spore-server --help"));
    assert!(actual.contains("under that checkout, not the current project"));
    for obsolete in [
        "inside pi",
        "Pi documentation",
        "pi docs",
        "PI_*",
        "earendil-works",
        "node_modules",
        "docs/extensions.md",
        "docs/packages.md",
        "docs/sdk.md",
    ] {
        assert!(
            !actual.contains(obsolete),
            "unexpected upstream runtime hint: {obsolete}"
        );
    }
    assert_eq!(config.effective_tools().len(), 4);
    let reference = spore_agent::native::pi::contract();
    assert!(
        reference["sections"]["preamble"]
            .as_str()
            .unwrap()
            .contains("inside pi")
    );
    assert!(
        reference["sections"]["docs"]
            .as_str()
            .unwrap()
            .contains("Pi documentation")
    );
    let rendered = native::assets(&config).unwrap();
    assert_eq!(rendered["upstream_files"], reference["upstream_files"]);
    for (actual, upstream) in rendered["tools"]
        .as_array()
        .unwrap()
        .iter()
        .zip(reference["tools"].as_array().unwrap())
    {
        assert_eq!(actual["parameters"], upstream["parameters"]);
    }
    let manifest = native::manifest(&config).unwrap();
    assert_eq!(manifest["pi_contract_sha256"].as_str().unwrap().len(), 64);
    assert!(
        manifest["loop_runtime"]
            .as_str()
            .unwrap()
            .contains("spore-slim loop")
    );
    for system in [Source::Spore, Source::Pi] {
        for instructions in [Source::Spore, Source::Pi] {
            let mut mixed = config.clone();
            mixed.agent_backend.system_prompt = Some(system);
            mixed.agent_backend.instructions = Some(instructions);
            let prompt = spore_harness::prompt::system(&mixed).unwrap();
            assert!(prompt.starts_with("You are Spore,"));
            assert!(!prompt.contains("inside pi"));
            assert!(!prompt.contains("Pi documentation"));
            assert!(!prompt.contains("PI_*"));
            assert_eq!(prompt.contains("Spore documentation"), system == Source::Pi);
            assert_eq!(prompt.contains("# Workflow"), instructions == Source::Spore);
        }
    }
}
#[tokio::test]
async fn rewrite_context_preserves_provider_replay_and_validated_images() {
    let provider = Arc::new(Summary(Mutex::new(vec![])));
    let context = native::Context::new(&Config::default(), provider.clone()).unwrap();
    let image = spore_models::ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
    let mut assistant = Message::assistant_text("previous answer");
    assistant.provider_data = Some(
        json!([{"type":"reasoning","id":"reasoning-id","encrypted_content":"opaque-fixture"}]),
    );
    let request = Request {
        system: "system".into(),
        messages: vec![Message::user("look").with_image(image), assistant].into(),
        tools: vec![],
        max_output_tokens: 64,
    };
    let prepared = context
        .apply(request.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(prepared.messages).unwrap(),
        serde_json::to_value(&request.messages).unwrap()
    );
    assert!(provider.0.lock().unwrap().is_empty());
    let mut invalid = request;
    invalid.messages[0].images[0].data = "invalid".into();
    assert!(
        context
            .apply(invalid, CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pi_context_compacts_without_rewriting_durable_history_and_retains_retry_tail() {
    let provider = Arc::new(Summary(Mutex::new(vec![])));
    let config = Config {
        agent_backend: composition(),
        compact_reserve_tokens: 1024,
        compact_keep_recent_tokens: 64,
        ..Default::default()
    };
    let context = native::Context::new(&config, provider.clone()).unwrap();
    let mut messages = vec![];
    for n in 0..8 {
        messages.push(Message::user(format!(
            "request {n} {}",
            "word ".repeat(500)
        )));
        messages.push(Message::assistant_text(format!("answer {n}")));
    }
    let request = Request {
        system: "system".into(),
        messages: messages.into(),
        tools: vec![],
        max_output_tokens: 1024,
    };
    let (result, usage) = context
        .recover(request.clone(), CancellationToken::new())
        .await;
    let unchanged = result.unwrap().expect("force compaction");
    assert_eq!(
        serde_json::to_value(&unchanged.messages).unwrap(),
        serde_json::to_value(&request.messages).unwrap()
    );
    assert!(!usage.is_empty());
    assert!(!provider.0.lock().unwrap().is_empty());
    let view = context.model_view(request.clone()).unwrap();
    assert!(view.messages.len() < request.messages.len());
    assert!(view.messages[0].text.contains("compact offline summary"));
    let mut retry = request.clone();
    retry.messages.push(Message::user("retry-tail"));
    assert_eq!(
        context
            .model_view(retry)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .text,
        "retry-tail"
    );
    let mut stale = request;
    stale.messages[0].text = "changed-prefix".into();
    assert!(context.model_view(stale).is_err());
}
async fn fixture(response: String) -> (String, tokio::task::JoinHandle<Value>) {
    fixture_status(response, 200).await
}
async fn fixture_status(response: String, status: u16) -> (String, tokio::task::JoinHandle<Value>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) =
            tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let mut bytes = vec![];
        let mut buffer = [0; 4096];
        let (start, length) = loop {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buffer[..count]);
            assert!(bytes.len() < 1_048_576);
            if let Some(index) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&bytes[..index]);
                let length = header
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|v| v.parse::<usize>().ok())
                    })
                    .unwrap();
                break (index + 4, length);
            }
        };
        while bytes.len() < start + length {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buffer[..count]);
        }
        let request: Value = serde_json::from_slice(&bytes[start..start + length]).unwrap();
        let header = format!(
            "HTTP/1.1 {status} Fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            },
            response.len()
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(response.as_bytes()).await.unwrap();
        request
    });
    (format!("http://{address}/v1/chat/completions"), handle)
}
#[derive(Default)]
struct Journal(Vec<Value>);
impl spore_agent::SessionStore for Journal {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        self.0.push(value);
        Ok(())
    }
}
struct Transport {
    config: Config,
    endpoints: Mutex<std::collections::VecDeque<String>>,
}
#[async_trait]
impl Provider for Transport {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: self.config.model_id().into(),
            context_tokens: 100_000,
            ..Default::default()
        }
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let mut config = self.config.clone();
        config.endpoint = Some(
            self.endpoints
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected transport request"),
        );
        native::stream(
            &config,
            Secret::new("offline-fixture-key"),
            request,
            1_000_000,
            events,
            cancel,
            false,
        )
        .await
    }
}
#[derive(Default)]
struct CountContext(std::sync::atomic::AtomicUsize);
#[async_trait]
impl ContextPass for CountContext {
    async fn apply(&self, request: Request, _: CancellationToken) -> Result<Request, ModelError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(request)
    }
}
fn streamed_reply(delta: Value, finish: &str) -> String {
    let chunk = json!({"id":"offline","object":"chat.completion.chunk","created":0,"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
    let done = json!({"id":"offline","object":"chat.completion.chunk","created":0,"choices":[{"index":0,"delta":{},"finish_reason":finish}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10,"prompt_tokens_details":{"cached_tokens":5}}});
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}
#[tokio::test]
async fn full_pi_agent_session_transport_and_guarded_tools_work_with_both_context_sources() {
    use spore_policy::{ExecutionProfile, Mode, ToolPolicy, select_backend};
    for context_source in [Source::Pi, Source::Spore] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "before\n").unwrap();
        let config = Config {
            workspace: root.path().into(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            mode: Mode::Act,
            delegation_enabled: false,
            provider: Some(Kind::CommandCode),
            model: Some("deepseek/deepseek-v4.1-flash".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            agent_backend: Composition {
                context: Some(context_source),
                ..composition()
            },
            ..Default::default()
        };
        let mut endpoints = std::collections::VecDeque::new();
        let mut fixtures = vec![];
        for (id, name, args) in [
            ("read-one", "read", json!({"path":"file"})),
            (
                "edit-one",
                "edit",
                json!({"path":"file","edits":[{"oldText":"before","newText":"after"}]}),
            ),
        ] {
            let delta = json!({"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]});
            let (endpoint, server) = fixture(streamed_reply(delta, "tool_calls")).await;
            endpoints.push_back(endpoint);
            fixtures.push(server);
        }
        let (endpoint, server) = fixture(streamed_reply(
            json!({"role":"assistant","content":"completed"}),
            "stop",
        ))
        .await;
        endpoints.push_back(endpoint);
        fixtures.push(server);
        let provider = Arc::new(Transport {
            config: config.clone(),
            endpoints: Mutex::new(endpoints),
        });
        let environment = select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let tools =
            spore_tools::native::compose(&config.agent_backend, &native::assets(&config).unwrap())
                .unwrap();
        let context = Arc::new(CountContext::default());
        let agent = spore_agent::Agent::new(
            provider,
            tools,
            environment.clone(),
            ToolPolicy::new(Mode::Act, ["read", "bash", "edit", "write"]),
        )
        .unwrap()
        .with_context(context.clone())
        .with_native_composition(config.agent_backend.clone());
        let system = spore_harness::prompt::system(&config).unwrap();
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let mut history = vec![];
        let mut journal = Journal::default();
        let result = agent
            .run(
                spore_agent::Turn {
                    system: &system,
                    prompt: "read and edit file",
                    history: &mut history,
                    store: &mut journal,
                },
                tx,
                CancellationToken::new(),
            )
            .await;
        drain.await.unwrap();
        assert_eq!(result.unwrap(), "completed");
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "after\n"
        );
        assert_eq!(
            history
                .iter()
                .filter(|m| m.role == "tool" && !m.is_error)
                .count(),
            2
        );
        assert_eq!(
            context.0.load(std::sync::atomic::Ordering::Relaxed),
            // Regular context runs before each request and once at turn completion.
            if context_source == Source::Pi { 0 } else { 4 }
        );
        assert_eq!(journal.0.iter().filter(|r| r["type"] == "usage").count(), 3);
        for server in fixtures {
            let wire = server.await.unwrap();
            assert_eq!(wire["model"], "deepseek/deepseek-v4.1-flash");
            assert_eq!(wire["reasoning_effort"], "medium");
            assert_eq!(wire["messages"][0]["content"], system);
        }
        environment.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn pi_transport_preserves_safe_error_classes_for_session_recovery() {
    for (status, message, expected) in [
        (400, "maximum context length exceeded", "context"),
        (503, "temporary server error", "retry"),
        (401, "invalid API key", "terminal"),
    ] {
        let (endpoint, server) = fixture_status(
            json!({"error":{"message":message,"type":"fixture"}}).to_string(),
            status,
        )
        .await;
        let config = Config {
            agent_backend: composition(),
            provider: Some(Kind::CommandCode),
            model: Some("deepseek/deepseek-v4.1-flash".into()),
            endpoint: Some(endpoint),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(128);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = native::stream(
            &config,
            Secret::new("offline-fixture-key"),
            Request {
                system: "test".into(),
                messages: vec![Message::user("test")].into(),
                tools: vec![],
                max_output_tokens: 100,
            },
            1_000_000,
            tx,
            CancellationToken::new(),
            false,
        )
        .await;
        drain.await.unwrap();
        let _ = server.await.unwrap();
        let error = result.unwrap_err();
        match expected {
            "context" => assert!(matches!(error, ModelError::ContextLimit), "{error:?}"),
            "retry" => assert!(error.can_retry(), "{error:?}"),
            _ => assert!(!error.can_retry(), "{error:?}"),
        }
        assert!(!error.to_string().contains("invalid API key"));
    }
}

/// The SDK clamps `max_tokens` to the model's context window. The transport must
/// describe the real window, or a long session is clamped to one output token.
#[tokio::test]
async fn sdk_transport_does_not_clamp_output_tokens_below_the_real_context_window() {
    let (endpoint, server) = fixture(streamed_reply(
        json!({"role":"assistant","content":"ok"}),
        "stop",
    ))
    .await;
    let config = Config {
        agent_backend: composition(),
        provider: Some(Kind::CommandCode),
        model: Some("deepseek/deepseek-v4.1-flash".into()),
        endpoint: Some(endpoint),
        ..Default::default()
    };
    // About 285k estimated tokens: above the old fixed 262,144 window, far below 1M.
    let request = Request {
        system: "system".into(),
        messages: vec![Message::user("x".repeat(1_000_000))].into(),
        tools: vec![],
        max_output_tokens: 64_000,
    };
    let (tx, mut rx) = mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = native::stream(
        &config,
        Secret::new("offline-fixture-key"),
        request,
        1_000_000,
        tx,
        CancellationToken::new(),
        false,
    )
    .await;
    drain.await.unwrap();
    let wire = server.await.unwrap();
    result.unwrap();
    let sent = wire["max_tokens"]
        .as_u64()
        .or(wire["max_completion_tokens"].as_u64());
    assert_eq!(sent, Some(64_000), "wire: max_tokens was clamped");
}

/// DeepSeek-family routes need earlier reasoning sent back as `reasoning_content`.
/// Without it the model re-derives its plan on every request (about 4x the output).
#[tokio::test]
async fn sdk_transport_replays_prior_reasoning_as_reasoning_content() {
    let (endpoint, server) = fixture(streamed_reply(
        json!({"role":"assistant","content":"ok"}),
        "stop",
    ))
    .await;
    let config = Config {
        agent_backend: composition(),
        provider: Some(Kind::CommandCode),
        model: Some("deepseek/deepseek-v4.1-flash".into()),
        reasoning_effort: Some(ReasoningEffort::High),
        endpoint: Some(endpoint),
        ..Default::default()
    };
    let mut assistant = Message::assistant_text("");
    assistant.tool_calls = vec![spore_models::ToolCall {
        id: "call_1".into(),
        name: "bash".into(),
        arguments: json!({"command":"ls"}),
    }];
    assistant.provider_data = Some(json!({"spore_reasoning":"prior thought"}));
    let request = Request {
        system: "system".into(),
        messages: vec![
            Message::user("task"),
            assistant,
            Message::tool("call_1", "file", false),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 1234,
    };
    let (tx, mut rx) = mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = native::stream(
        &config,
        Secret::new("offline-fixture-key"),
        request,
        1_000_000,
        tx,
        CancellationToken::new(),
        false,
    )
    .await;
    drain.await.unwrap();
    let wire = server.await.unwrap();
    result.unwrap();
    let replayed = wire["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant message on the wire");
    assert_eq!(replayed["reasoning_content"], "prior thought", "{replayed}");
}

#[tokio::test]
async fn sdk_transport_preserves_model_reasoning_and_strict_json_tool_argument_rejection() {
    for arguments in [
        "{\"path\":\"file\",\"zero\":0,\"flag\":false}",
        "{\"path\":",
    ] {
        let chunk = json!({"id":"offline","object":"chat.completion.chunk","created":0,"model":"deepseek/deepseek-v4.1-flash","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call","type":"function","function":{"name":"read","arguments":arguments}}]},"finish_reason":null}]});
        let done = json!({"id":"offline","object":"chat.completion.chunk","created":0,"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10,"prompt_tokens_details":{"cached_tokens":5}}});
        let (endpoint, server) =
            fixture(format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")).await;
        let config = Config {
            agent_backend: composition(),
            provider: Some(Kind::CommandCode),
            model: Some("deepseek/deepseek-v4.1-flash".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            endpoint: Some(endpoint),
            ..Default::default()
        };
        let request = Request {
            system: "system".into(),
            messages: vec![Message::user("test")].into(),
            tools: vec![],
            max_output_tokens: 1234,
        };
        let (tx, mut rx) = mpsc::channel(128);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = native::stream(
            &config,
            Secret::new("offline-fixture-key"),
            request,
            1_000_000,
            tx,
            CancellationToken::new(),
            false,
        )
        .await;
        drain.await.unwrap();
        let wire = server.await.unwrap();
        assert_eq!(wire["model"], "deepseek/deepseek-v4.1-flash");
        assert_eq!(wire["reasoning_effort"], "medium");
        if arguments.ends_with('}') {
            let reply = result.unwrap();
            assert_eq!(reply.tool_calls[0].arguments["flag"], false);
            assert_eq!(reply.usage.output_tokens, 3);
            assert_eq!(reply.usage.input_tokens, 2);
            assert_eq!(reply.usage.cache_read_tokens, 5);
        } else {
            assert!(
                matches!(result, Err(ModelError::IncompleteToolCall(_))),
                "{result:?}"
            );
        }
    }
}
