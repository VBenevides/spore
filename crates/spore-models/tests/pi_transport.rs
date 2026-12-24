//! Offline golden request captured from Pi 1.10.0 streamSimple on loopback.
use serde_json::{Value, json};
use spore_models::{
    Message, Provider, ReasoningEffort, Reply, Request, ToolCall, ToolDefinition,
    auth::{Credential, CredentialStore, Secret},
    http::{HttpProvider, Kind},
    oauth::SubscriptionProvider,
};

fn request() -> Request {
    Request {
        system: "system".into(),
        messages: vec![
            Message::user("task"),
            Message::assistant(&Reply {
                reasoning: "prior thought".into(),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"file","zero":0,"flag":false}),
                }],
                ..Default::default()
            }),
            Message::tool("call_1", "file content", false),
        ]
        .into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "Read file".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        }],
        max_output_tokens: 1234,
    }
}
fn provider() -> HttpProvider {
    HttpProvider::new(
        Kind::CommandCode,
        "deepseek/deepseek-v4.1-flash",
        Secret::new("offline"),
        None,
        None,
    )
    .unwrap()
    .with_reasoning(Some(ReasoningEffort::High))
    .unwrap()
}
fn normalize(mut body: Value) -> Value {
    let args = &mut body["messages"][2]["tool_calls"][0]["function"]["arguments"];
    *args = serde_json::from_str(args.as_str().unwrap()).unwrap();
    body
}
#[test]
fn rust_pi_transport_matches_pinned_pi_wire_fixture() {
    let actual = provider()
        .with_pi_compatibility()
        .unwrap()
        .payload(&request())
        .unwrap();
    let expected = serde_json::from_str(include_str!("pi-commandcode.json")).unwrap();
    assert_eq!(normalize(actual), normalize(expected));
}
#[test]
fn transport_choice_is_independent_and_does_not_change_spore_payloads() {
    let spore = provider().payload(&request()).unwrap();
    assert!(spore["messages"][1]["content"].is_string());
    assert_eq!(spore["max_tokens"], 1234);
    let pi = provider()
        .with_pi_compatibility()
        .unwrap()
        .without_reasoning()
        .payload(&request())
        .unwrap();
    assert_eq!(pi["reasoning_effort"], "off");
    assert_eq!(pi["max_completion_tokens"], 1234);
    let pi = provider()
        .with_pi_compatibility()
        .unwrap()
        .with_reasoning_replay(false)
        .payload(&request())
        .unwrap();
    assert!(pi["messages"][2].get("reasoning_content").is_none());
}
#[test]
fn pi_transport_rejects_opaque_metadata_and_handles_missing_or_empty_reasoning() {
    let pi = provider().with_pi_compatibility().unwrap();
    for data in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!({"spore_reasoning":""})),
        Some(json!({"spore_reasoning":"zero"})),
    ] {
        let mut req = request();
        req.messages[1].provider_data = data;
        assert!(pi.payload(&req).is_ok());
    }
    for data in [
        json!({"spore_reasoning":false}),
        json!({"opaque":"private"}),
        json!(false),
    ] {
        let mut req = request();
        req.messages[1].provider_data = Some(data);
        assert!(pi.payload(&req).is_err());
    }
}

fn routes() -> [(Kind, &'static str); 11] {
    [
        (Kind::OpenAi, "/v1/chat/completions"),
        (Kind::OpenAi, "/v1/responses"),
        (Kind::OpenAiCompatible, "/v1/chat/completions"),
        (Kind::Anthropic, "/v1/messages"),
        (Kind::Claude, "/v1/messages"),
        (Kind::Codex, "/codex/responses"),
        (Kind::CommandCode, "/provider/v1/chat/completions"),
        (Kind::CommandCode, "/v1/generate"),
        (Kind::CommandCodeSub, "/v1/generate"),
        (Kind::OpenCode, "/openai/v1/chat/completions"),
        (Kind::OpenCodeGo, "/go/openai/v1/chat/completions"),
    ]
}

#[test]
fn rewrite_transport_preserves_every_provider_protocol_and_output_limit() {
    for (kind, path) in routes() {
        let endpoint = format!("http://127.0.0.1:1{path}");
        let provider = HttpProvider::new(
            kind,
            "test",
            Secret::new("offline"),
            Some(&endpoint),
            Some("account".into()),
        )
        .unwrap();
        let native = provider.payload(&request()).unwrap();
        let rewrite = provider
            .with_pi_compatibility()
            .unwrap()
            .payload(&request())
            .unwrap();
        if !path.ends_with("/chat/completions") {
            assert_eq!(rewrite, native, "{kind:?}: {path}");
        } else {
            assert!(rewrite["messages"][1]["content"].is_array(), "{kind:?}");
            let field = if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
                "max_tokens"
            } else {
                "max_completion_tokens"
            };
            assert_eq!(rewrite[field], 1234, "{kind:?}");
            assert_eq!(rewrite["stream_options"]["include_usage"], true);
            assert_eq!(rewrite["store"], false);
        }
    }
    // Model catalog routing must also survive, without an explicit endpoint.
    let provider =
        HttpProvider::new(Kind::OpenAi, "gpt-5.4", Secret::new("offline"), None, None).unwrap();
    let native = provider.payload(&request()).unwrap();
    assert!(native["input"].is_array());
    assert_eq!(
        provider
            .with_pi_compatibility()
            .unwrap()
            .payload(&request())
            .unwrap(),
        native
    );
}

#[test]
fn rewrite_chat_preserves_images_and_rejects_invalid_attachments() {
    for (kind, path) in routes()
        .into_iter()
        .filter(|(_, path)| path.ends_with("/chat/completions"))
    {
        let endpoint = format!("http://127.0.0.1:1{path}");
        let provider =
            HttpProvider::new(kind, "test", Secret::new("offline"), Some(&endpoint), None)
                .unwrap()
                .with_pi_compatibility()
                .unwrap();
        let image = spore_models::ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
        let mut input = request();
        input.messages[0].images.push(image);
        let body = provider.payload(&input).unwrap();
        assert_eq!(body["messages"][1]["content"][0]["text"], "task");
        assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
        input.messages[0].images[0].data = "invalid".into();
        assert!(provider.payload(&input).is_err());
    }
}

fn response_body(kind: Kind, path: &str, tool: bool) -> String {
    let args = json!({"path":"file","zero":0,"flag":false});
    let values = if path.ends_with("/generate") {
        let event = if tool {
            json!({"type":"tool-call","toolCallId":"next","toolName":"read","input":args})
        } else {
            json!({"type":"text-delta","text":"done"})
        };
        return format!(
            "{event}\n{}\n",
            json!({"type":"finish","finishReason":if tool {"tool-calls"} else {"stop"}})
        );
    } else if matches!(kind, Kind::Anthropic | Kind::Claude) {
        let (start, delta) = if tool {
            (
                json!({"type":"tool_use","id":"next","name":if kind == Kind::Claude {"Read"} else {"read"},"input":{}}),
                json!({"type":"input_json_delta","partial_json":args.to_string()}),
            )
        } else {
            (
                json!({"type":"text","text":""}),
                json!({"type":"text_delta","text":"done"}),
            )
        };
        vec![
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":start}),
            json!({"type":"content_block_delta","index":0,"delta":delta}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":if tool {"tool_use"} else {"end_turn"}},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]
    } else if path.ends_with("/responses") {
        let output = if tool {
            json!([{"type":"reasoning","id":"reasoning-id","encrypted_content":"opaque-fixture"},{"type":"function_call","call_id":"next","name":"read","arguments":args.to_string()}])
        } else {
            json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}])
        };
        let mut values = vec![];
        if !tool {
            values.push(json!({"type":"response.output_text.delta","delta":"done"}));
        }
        values.push(json!({"type":"response.completed","response":{"output":output,"usage":{"input_tokens":7,"output_tokens":3}}}));
        values
    } else {
        let delta = if tool {
            json!({"tool_calls":[{"index":0,"id":"next","type":"function","function":{"name":"read","arguments":args.to_string()}}]})
        } else {
            json!({"content":"done"})
        };
        return format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"delta":delta,"finish_reason":if tool {"tool_calls"} else {"stop"}}],"usage":{"prompt_tokens":7,"completion_tokens":3}})
        );
    };
    values
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect()
}

#[tokio::test]
async fn all_rewrite_routes_stream_tools_and_replay_followups_with_their_own_authentication() {
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::mpsc,
    };
    use tokio_util::sync::CancellationToken;
    for (kind, path) in routes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}{path}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(5), async move {
                let mut captured = vec![];
                for tool in [true, false] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut bytes = vec![];
                    let mut buffer = [0; 4096];
                    let (start, length, headers) = loop {
                        let count = socket.read(&mut buffer).await.unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&buffer[..count]);
                        assert!(bytes.len() <= 65536);
                        if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&bytes[..index]).to_lowercase();
                            let length = headers.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap().parse::<usize>().unwrap();
                            break (index + 4, length, headers);
                        }
                    };
                    while bytes.len() < start + length {
                        let count = socket.read(&mut buffer).await.unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&buffer[..count]);
                    }
                    captured.push((headers, serde_json::from_slice::<Value>(&bytes[start..start+length]).unwrap()));
                    let body = response_body(kind, path, tool);
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
                captured
            }).await.unwrap()
        });
        let root = tempfile::tempdir().unwrap();
        let provider: Box<dyn Provider> = if kind.subscription() {
            let store = CredentialStore::new(root.path().join("auth.json"));
            let account = store
                .add_account(
                    kind.credential_id(),
                    Credential::OAuth {
                        access: Secret::new("offline"),
                        refresh: Secret::new("private-refresh-fixture"),
                        expires_at: spore_models::auth::now() + 3600,
                        account_id: Some("account".into()),
                        org_id: Some("org".into()),
                    },
                    None,
                )
                .unwrap();
            store
                .select(kind.credential_id(), Some(&account.id))
                .unwrap();
            Box::new(
                SubscriptionProvider::new(kind, "test".into(), store, Some(endpoint))
                    .unwrap()
                    .with_pi_compatibility(),
            )
        } else {
            Box::new(
                HttpProvider::new(
                    kind,
                    "test",
                    Secret::new("offline"),
                    Some(&endpoint),
                    Some("account".into()),
                )
                .unwrap()
                .with_org_id(Some("org".into()))
                .with_pi_compatibility()
                .unwrap(),
            )
        };
        let (tx, mut rx) = mpsc::channel(128);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let mut input = request();
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            provider.stream(input.clone(), tx.clone(), CancellationToken::new()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply.tool_calls.len(), 1, "{kind:?}: {path}");
        assert_eq!(reply.tool_calls[0].name, "read");
        assert_eq!(
            reply.tool_calls[0].arguments,
            json!({"path":"file","zero":0,"flag":false})
        );
        input.messages.push(Message::assistant(&reply));
        input.messages.push(Message::tool("next", "result", false));
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            provider.stream(input, tx, CancellationToken::new()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply.text, "done", "{kind:?}: {path}");
        drain.await.unwrap();
        let captured = server.await.unwrap();
        for (headers, body) in &captured {
            assert!(headers.starts_with(&format!("post {path} ")));
            if kind == Kind::Anthropic {
                assert!(headers.contains("x-api-key: offline"));
                assert!(!headers.contains("authorization:"));
            } else {
                assert!(headers.contains("authorization: bearer offline"));
                assert!(!headers.contains("x-api-key:"));
            }
            assert!(!headers.contains("private-refresh-fixture"));
            if kind == Kind::Codex {
                assert!(headers.contains("chatgpt-account-id: account"));
            }
            if kind == Kind::Claude {
                assert!(headers.contains("oauth-2025-04-20"));
            }
            if kind == Kind::OpenCodeGo {
                assert!(headers.contains("x-org-id: org"));
            }
            assert_eq!(
                if path.ends_with("/generate") {
                    &body["params"]["model"]
                } else {
                    &body["model"]
                },
                "test"
            );
        }
        if path.ends_with("/responses") {
            assert!(
                captured[1].1["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["encrypted_content"] == "opaque-fixture")
            );
        }
    }
}
