use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Tool, Turn};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolDefinition, Usage,
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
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
struct Read;
#[async_trait]
impl Tool for Read {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: "schema-secret".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("unused".into())
    }
}
struct Recording {
    requests: Mutex<Vec<Request>>,
    retry: bool,
}
#[async_trait]
impl Provider for Recording {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request);
        if self.retry && requests.len() == 1 {
            return Err(ModelError::IncompleteToolCall(None));
        }
        Ok(Reply {
            text: "done".into(),
            usage: Usage {
                input_tokens: 7,
                cache_read_tokens: 3,
                cache_write_tokens: 2,
                output_tokens: 99,
            },
            ..Default::default()
        })
    }
}
async fn capture(enabled: bool, retry: bool) -> (Vec<Value>, Vec<Request>) {
    let provider = Arc::new(Recording {
        requests: Mutex::new(vec![]),
        retry,
    });
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(Read)],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read"]),
    )
    .unwrap();
    agent.set_request_diagnostics(enabled);
    let (tx, mut rx) = mpsc::channel(128);
    agent
        .run(
            Turn {
                system: "system-secret",
                prompt: "prompt-secret",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut metadata = vec![];
    while let Some(event) = rx.recv().await {
        if matches!(event, AgentEvent::RequestComposition { .. }) {
            metadata.push(serde_json::to_value(event).unwrap());
        }
    }
    let requests = provider.requests.lock().unwrap().clone();
    (metadata, requests)
}
#[tokio::test]
async fn diagnostics_preserve_payloads_tools_and_numeric_privacy() {
    let (metadata, enabled) = capture(true, false).await;
    let (disabled_metadata, disabled) = capture(false, false).await;
    assert!(disabled_metadata.is_empty());
    assert_eq!(
        serde_json::to_value(&enabled).unwrap(),
        serde_json::to_value(&disabled).unwrap()
    );
    assert_eq!(enabled[0].tools[0].name, "read");
    assert_eq!(metadata.len(), 1);
    assert_eq!(metadata[0]["input_tokens"], 12);
    assert_eq!(
        metadata[0]["sizes"],
        serde_json::to_value(enabled[0].composition_chars().unwrap()).unwrap()
    );
    assert_eq!(metadata[0].as_object().unwrap().len(), 6);
    for sentinel in ["system-secret", "prompt-secret", "schema-secret"] {
        assert!(!metadata[0].to_string().contains(sentinel));
    }
    assert!(
        metadata[0]["sizes"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_u64)
    );
}
#[tokio::test]
async fn repair_retry_keeps_identity_but_uses_its_own_changed_sizes() {
    let (metadata, requests) = capture(true, true).await;
    assert_eq!(metadata.len(), 2);
    assert_eq!(metadata[0]["request_id"], metadata[1]["request_id"]);
    assert_eq!(metadata[0]["attempt"], 1);
    assert_eq!(metadata[1]["attempt"], 2);
    assert!(metadata[0]["input_tokens"].is_null());
    assert_eq!(metadata[1]["input_tokens"], 12);
    for (row, request) in metadata.iter().zip(&requests) {
        assert_eq!(
            row["sizes"],
            serde_json::to_value(request.composition_chars().unwrap()).unwrap()
        );
    }
    assert_ne!(metadata[0]["sizes"], metadata[1]["sizes"]);
}
#[test]
fn source_counts_cover_empty_unicode_tool_results_and_other_context() {
    let mut request = Request {
        system: String::new(),
        messages: vec![].into(),
        tools: vec![],
        max_output_tokens: 1,
    };
    assert!(
        request
            .composition_chars()
            .unwrap()
            .values()
            .all(|n| *n == 0)
    );
    request.system = "β🦀".into();
    request.messages = vec![
        Message::tool("id", "file-secret", false),
        Message::user("user-secret"),
    ]
    .into();
    request.tools = vec![Read.definition()];
    let sizes = request.composition_chars().unwrap();
    assert_eq!(sizes["system_prompt_chars"], 2);
    assert_eq!(
        sizes["tool_definition_chars"],
        serde_json::to_string(&request.tools[0])
            .unwrap()
            .chars()
            .count() as u64
    );
    assert_eq!(
        sizes["tool_result_chars"],
        serde_json::to_string(&request.messages[0])
            .unwrap()
            .chars()
            .count() as u64
    );
    assert_eq!(
        sizes["other_context_chars"],
        serde_json::to_string(&request.messages[1])
            .unwrap()
            .chars()
            .count() as u64
    );
}

struct SchemaTool(&'static str);
#[async_trait]
impl Tool for SchemaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: self.0.into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("unused".into())
    }
}

async fn request_started(description: &'static str, enabled: bool) -> Value {
    let agent = Agent::new(
        Arc::new(Recording {
            requests: Mutex::new(vec![]),
            retry: false,
        }),
        vec![Arc::new(SchemaTool(description))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read"]),
    )
    .unwrap()
    .with_request_profile(Some("minimal".into()), Some("spore-slim".into()));
    agent.set_request_diagnostics(enabled);
    let (tx, mut rx) = mpsc::channel(128);
    agent
        .run(
            Turn {
                system: "system-secret",
                prompt: "prompt-secret",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    while let Some(event) = rx.recv().await {
        if let AgentEvent::RequestStarted {
            prompt_sha256,
            tool_schema_sha256,
            profile,
            agent_backend,
            purpose,
            ..
        } = event
        {
            return json!({
                "purpose":purpose,
                "prompt_sha256":prompt_sha256,
                "tool_schema_sha256":tool_schema_sha256,
                "profile":profile,
                "agent_backend":agent_backend,
            });
        }
    }
    panic!("request_started was not emitted");
}

#[tokio::test]
async fn request_provenance_hashes_schemas_without_raw_prompt_or_schema_text() {
    let first = request_started("schema-secret-one", true).await;
    let second = request_started("schema-secret-two", true).await;
    let disabled = request_started("schema-secret-one", false).await;
    assert_eq!(first, disabled);
    assert_eq!(first["profile"], "minimal");
    assert_eq!(first["agent_backend"], "spore-slim");
    assert_eq!(first["purpose"], "main");
    for key in ["prompt_sha256", "tool_schema_sha256"] {
        let hash = first[key].as_str().expect("hash");
        assert_eq!(hash.len(), 64);
        assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    // Same tool name, different advertised schema -> different schema hash.
    assert_eq!(first["prompt_sha256"], second["prompt_sha256"]);
    assert_ne!(first["tool_schema_sha256"], second["tool_schema_sha256"]);
    for sentinel in ["system-secret", "prompt-secret", "schema-secret"] {
        assert!(!first.to_string().contains(sentinel));
        assert!(!second.to_string().contains(sentinel));
    }
}
