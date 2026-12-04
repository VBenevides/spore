use async_trait::async_trait;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use spore_models::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, Usage};
use spore_server::api_proxy::{self, adapters};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Mock {
    requests: Arc<Mutex<Vec<Request>>>,
    fail: bool,
}
#[async_trait]
impl Provider for Mock {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "configured-model".into(),
            context_tokens: 32000,
            output_tokens: 4096,
            tools: true,
        }
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request);
        if self.fail {
            return Err(ModelError::Provider("secret-provider-credential".into()));
        }
        events
            .send(ModelEvent::TextDelta("Hello".into()))
            .await
            .unwrap();
        events
            .send(ModelEvent::TextDelta(" world".into()))
            .await
            .unwrap();
        Ok(Reply {
            text: "Hello world".into(),
            tool_calls: vec![ToolCall {
                id: "call_1".into(),
                name: "exec".into(),
                arguments: json!({"command":"do not execute"}),
            }],
            usage: Usage {
                input_tokens: 10,
                output_tokens: 3,
                cache_read_tokens: 2,
                cache_write_tokens: 1,
            },
            ..Reply::default()
        })
    }
}
fn setup(fail: bool) -> (api_proxy::Handler, Arc<Mutex<Vec<Request>>>) {
    let requests = Arc::new(Mutex::new(vec![]));
    let provider: Arc<dyn Provider> = Arc::new(Mock {
        requests: requests.clone(),
        fail,
    });
    let resolver: adapters::Resolver = Arc::new(move || Ok(provider.clone()));
    // These tests exercise every endpoint regardless of the route family.
    let config = spore_protocol::api_proxy::Config {
        compatibility: spore_protocol::api_proxy::Compatibility::Both,
        ..Default::default()
    };
    (adapters::handler(config, resolver), requests)
}
async fn body(response: api_proxy::HttpResponse) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}
fn fixtures() -> Vec<(&'static str, Value)> {
    vec![
        (
            "/v1/chat/completions",
            json!({"model":"ignored-client-model","messages":[{"role":"system","content":"client system"},{"role":"user","content":"question"}],"tools":[{"type":"function","function":{"name":"exec","description":"client only","parameters":{"type":"object"}}}]}),
        ),
        (
            "/v1/responses",
            json!({"input":"question","instructions":"client system","store":false,"tools":[{"type":"function","name":"exec","description":"client only","parameters":{"type":"object"}}]}),
        ),
        (
            "/v1/messages",
            json!({"model":"ignored-client-model","max_tokens":128,"system":"client system","messages":[{"role":"user","content":[{"type":"text","text":"question"}]}],"tools":[{"name":"exec","description":"client only","input_schema":{"type":"object"}}]}),
        ),
    ]
}

#[tokio::test]
async fn normal_output_tools_usage_and_request_isolation() {
    let (handler, requests) = setup(false);
    for (path, value) in fixtures() {
        let result = adapters::call(&handler, path, value).await;
        assert_eq!(result.status(), 200);
        let value: Value = serde_json::from_str(&body(result).await).unwrap();
        assert_eq!(value["model"], "configured-model");
        match path {
            "/v1/chat/completions" => {
                assert_eq!(value["choices"][0]["message"]["content"], "Hello world");
                assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
                assert_eq!(value["usage"]["prompt_tokens"], 13);
            }
            "/v1/responses" => {
                assert_eq!(value["output"][0]["content"][0]["text"], "Hello world");
                assert_eq!(value["output"][1]["call_id"], "call_1");
                assert_eq!(value["usage"]["input_tokens"], 13);
            }
            _ => {
                assert_eq!(value["content"][0]["text"], "Hello world");
                assert_eq!(value["content"][1]["type"], "tool_use");
                assert_eq!(value["usage"]["input_tokens"], 10);
            }
        }
    }
    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 3);
    for request in captured.iter() {
        assert_eq!(request.system, "client system");
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].text, "question");
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "exec");
    }
}

#[tokio::test]
async fn streams_have_text_tool_events_usage_and_terminal_events() {
    let (handler, _) = setup(false);
    for (path, mut value) in fixtures() {
        value["stream"] = json!(true);
        if path.contains("chat") {
            value["stream_options"] = json!({"include_usage":true});
        }
        let result = adapters::call(&handler, path, value).await;
        assert_eq!(result.headers()["content-type"], "text/event-stream");
        let text = body(result).await;
        assert!(text.contains("Hello"), "{text}");
        assert!(text.contains("call_1"), "{text}");
        assert!(text.contains("output_tokens") || text.contains("completion_tokens"));
        assert!(!text.contains("secret"));
        let terminal = if path.contains("chat") {
            "data: [DONE]"
        } else if path.contains("responses") {
            "event: response.completed"
        } else {
            "event: message_stop"
        };
        assert!(text.contains(terminal), "{text}");
    }
}

#[tokio::test]
async fn tool_results_round_trip_without_execution() {
    let (handler, requests) = setup(false);
    let cases = [
        (
            "/v1/chat/completions",
            json!({"messages":[{"role":"assistant","content":null,"tool_calls":[{"type":"function","id":"c","function":{"name":"exec","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c","content":"result"}]}),
        ),
        (
            "/v1/responses",
            json!({"input":[{"type":"function_call","call_id":"c","name":"exec","arguments":"{}"},{"type":"function_call_output","call_id":"c","output":"result"}]}),
        ),
        (
            "/v1/messages",
            json!({"max_tokens":128,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"c","name":"exec","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"result"}]}]}),
        ),
    ];
    for (path, value) in cases {
        assert_eq!(adapters::call(&handler, path, value).await.status(), 200);
    }
    for request in requests.lock().unwrap().iter() {
        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].tool_calls[0].name, "exec");
        assert_eq!(request.messages[1].tool_call_id.as_deref(), Some("c"));
        assert_eq!(request.messages[1].text, "result");
    }
}

#[tokio::test]
async fn unsupported_fields_and_disabled_routes_fail_before_provider_calls() {
    let (handler, requests) = setup(false);
    for (path, mut value) in fixtures() {
        value["logprobs"] = json!(true);
        let response = adapters::call(&handler, path, value).await;
        assert_eq!(response.status(), 400);
        assert!(
            body(response)
                .await
                .contains("Unsupported request field: logprobs")
        );
    }
    let value = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"private"}}]}]});
    assert_eq!(
        adapters::call(&handler, "/v1/chat/completions", value)
            .await
            .status(),
        400
    );
    assert!(requests.lock().unwrap().is_empty());
    let resolver: adapters::Resolver = Arc::new(|| panic!("disabled endpoint resolved provider"));
    let config = spore_protocol::api_proxy::Config {
        compatibility: spore_protocol::api_proxy::Compatibility::Openai,
        ..Default::default()
    };
    let handler = adapters::handler(config, resolver);
    assert_eq!(
        adapters::call(&handler, "/v1/messages", json!({}))
            .await
            .status(),
        404
    );
}

#[tokio::test]
async fn client_preferences_are_accepted_and_never_forwarded() {
    let (handler, requests) = setup(false);
    for (path, mut value) in fixtures() {
        value["temperature"] = json!(0.2);
        value["top_p"] = json!(0.9);
        let response = adapters::call(&handler, path, value).await;
        assert_ne!(response.status(), 400, "{path}");
    }
    assert_eq!(requests.lock().unwrap().len(), fixtures().len());
}

#[tokio::test]
async fn response_format_becomes_an_instruction_and_non_json_fails_closed() {
    let (handler, requests) = setup(false);
    let value = json!({
        "messages": [{"role": "user", "content": "question"}],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "status", "strict": true,
            "schema": {"type": "object", "properties": {"message": {"type": "string"}}, "required": ["message"]}
        }}
    });
    let response = adapters::call(&handler, "/v1/chat/completions", value).await;
    assert_eq!(response.status(), 502);
    assert!(body(response).await.contains("did not return JSON"));
    let captured = requests.lock().unwrap();
    assert!(captured[0].system.contains("\"message\""));
    assert!(captured[0].system.contains("Return one JSON value"));
}

#[tokio::test]
async fn malformed_response_format_is_rejected_by_name() {
    let (handler, requests) = setup(false);
    for format in [
        json!({"type": "xml"}),
        json!({"type": "json_schema"}),
        json!({"type": "json_schema", "json_schema": {"name": "x", "schema": 1}}),
    ] {
        let value = json!({
            "messages": [{"role": "user", "content": "question"}],
            "response_format": format
        });
        let response = adapters::call(&handler, "/v1/chat/completions", value).await;
        assert_eq!(response.status(), 400);
        assert!(body(response).await.contains("response_format"));
    }
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn provider_errors_are_redacted_in_json_and_streams() {
    let (handler, _) = setup(true);
    for (path, mut value) in fixtures() {
        let response = adapters::call(&handler, path, value.clone()).await;
        assert_eq!(response.status(), 502);
        assert!(!body(response).await.contains("secret-provider"));
        value["stream"] = json!(true);
        let text = body(adapters::call(&handler, path, value).await).await;
        assert!(text.contains("error"));
        assert!(!text.contains("secret-provider"));
    }
}

struct Pending {
    started: Arc<tokio::sync::Notify>,
    cancelled: Arc<tokio::sync::Notify>,
}
struct NotifyDrop(Arc<tokio::sync::Notify>);
impl Drop for NotifyDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}
#[async_trait]
impl Provider for Pending {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "pending".into(),
            context_tokens: 32000,
            output_tokens: 4096,
            tools: false,
        }
    }
    async fn stream(
        &self,
        _: Request,
        _: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let _guard = NotifyDrop(self.cancelled.clone());
        self.started.notify_one();
        cancel.cancelled().await;
        Err(ModelError::Provider("cancelled".into()))
    }
}
#[tokio::test]
async fn dropping_stream_body_cancels_provider() {
    let started = Arc::new(tokio::sync::Notify::new());
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let provider: Arc<dyn Provider> = Arc::new(Pending {
        started: started.clone(),
        cancelled: cancelled.clone(),
    });
    let handler = adapters::handler(
        spore_protocol::api_proxy::Config {
            compatibility: spore_protocol::api_proxy::Compatibility::Both,
            ..Default::default()
        },
        Arc::new(move || Ok(provider.clone())),
    );
    let response = adapters::call(
        &handler,
        "/v1/responses",
        json!({"input":"hello","stream":true}),
    )
    .await;
    started.notified().await;
    drop(response);
    tokio::time::timeout(std::time::Duration::from_secs(2), cancelled.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn models_lists_the_single_configured_route() {
    let (handler, requests) = setup(false);
    let response = adapters::get(&handler, "/v1/models").await;
    assert_eq!(response.status(), 200);
    let value: Value = serde_json::from_str(&body(response).await).unwrap();
    assert_eq!(value["object"], "list");
    assert_eq!(value["data"].as_array().unwrap().len(), 1);
    assert_eq!(value["data"][0]["id"], "configured-model");
    assert_eq!(value["data"][0]["object"], "model");
    assert!(!value.to_string().contains("secret"));
    assert!(requests.lock().unwrap().is_empty(), "no provider call");
    assert_eq!(adapters::get(&handler, "/v1/unknown").await.status(), 404);
}

#[tokio::test]
async fn models_is_refused_when_the_route_is_unavailable() {
    let resolver: adapters::Resolver = Arc::new(|| Err("Proxy provider route is unavailable"));
    let handler = adapters::handler(Default::default(), resolver);
    assert_eq!(adapters::get(&handler, "/v1/models").await.status(), 503);
}

#[tokio::test]
async fn count_tokens_returns_a_stable_estimate_without_a_provider_call() {
    let (handler, requests) = setup(false);
    let body_value = json!({
        "messages": [{"role": "user", "content": "count this text please"}]
    });
    let first = adapters::call(&handler, "/v1/messages/count_tokens", body_value.clone()).await;
    assert_eq!(first.status(), 200);
    let value: Value = serde_json::from_str(&body(first).await).unwrap();
    let count = value["input_tokens"].as_u64().unwrap();
    assert!(count > 0, "{value}");
    assert_eq!(value["estimate"], true);
    assert!(value["note"].as_str().unwrap().contains("Estimated"));
    let second = adapters::call(&handler, "/v1/messages/count_tokens", body_value).await;
    let again: Value = serde_json::from_str(&body(second).await).unwrap();
    assert_eq!(again["input_tokens"].as_u64().unwrap(), count);
    assert!(requests.lock().unwrap().is_empty(), "no provider call");
}

#[tokio::test]
async fn count_tokens_fails_closed_and_follows_the_messages_switch() {
    let (handler, requests) = setup(false);
    let unsupported = json!({
        "messages": [{"role": "user", "content": [{"type": "image", "source": {}}]}]
    });
    assert_eq!(
        adapters::call(&handler, "/v1/messages/count_tokens", unsupported)
            .await
            .status(),
        400
    );
    assert_eq!(
        adapters::call(
            &handler,
            "/v1/messages/count_tokens",
            json!({"messages": []})
        )
        .await
        .status(),
        400
    );
    let config = spore_protocol::api_proxy::Config {
        compatibility: spore_protocol::api_proxy::Compatibility::Openai,
        ..Default::default()
    };
    let resolver: adapters::Resolver = Arc::new(|| panic!("disabled endpoint resolved provider"));
    let disabled = adapters::handler(config, resolver);
    assert_eq!(
        adapters::call(
            &disabled,
            "/v1/messages/count_tokens",
            json!({"messages": [{"role": "user", "content": "text"}]})
        )
        .await
        .status(),
        404
    );
    assert!(requests.lock().unwrap().is_empty());
}
