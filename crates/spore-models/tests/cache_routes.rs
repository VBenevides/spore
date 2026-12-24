use serde_json::{Value, json};
use spore_models::{
    Message, Provider, Request,
    auth::Secret,
    http::{HttpProvider, Kind},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

fn fixture_response(kind: Kind, responses: bool) -> &'static str {
    if matches!(kind, Kind::Anthropic | Kind::Claude) {
        concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":30,\"cache_read_input_tokens\":60}}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
    } else if responses {
        "data: {\"type\":\"response.completed\",\"response\":{\"output\":[],\"usage\":{\"input_tokens\":100,\"output_tokens\":5,\"input_tokens_details\":{\"cached_tokens\":60}}}}\n\n"
    } else if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"prompt_cache_hit_tokens\":60,\"prompt_cache_miss_tokens\":40}}\n\ndata: [DONE]\n\n"
    } else {
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":60}}}\n\ndata: [DONE]\n\n"
    }
}

/// Read one HTTP request and return its lowercase headers and JSON body.
async fn read_request(socket: &mut tokio::net::TcpStream) -> (String, Value) {
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 4096];
        let count = socket.read(&mut chunk).await.unwrap();
        assert!(count > 0, "request ended before its body");
        bytes.extend_from_slice(&chunk[..count]);
        assert!(bytes.len() <= 65_536, "fixture request exceeds its bound");
        let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .map(str::parse)
            })
            .unwrap()
            .unwrap();
        if bytes.len() >= end + 4 + length {
            let body = serde_json::from_slice::<Value>(&bytes[end + 4..end + 4 + length]).unwrap();
            return (headers.to_ascii_lowercase(), body);
        }
    }
}

fn assert_usage(kind: Kind, anthropic: bool, reply: &spore_models::Reply) {
    assert_eq!(reply.usage.cache_read_tokens, 60, "{kind:?}");
    assert_eq!(
        reply.usage.cache_write_tokens,
        if anthropic { 30 } else { 0 },
        "{kind:?}"
    );
    assert_eq!(
        reply.usage.input_tokens,
        if anthropic { 10 } else { 40 },
        "{kind:?}"
    );
    assert_eq!(reply.usage.prompt_tokens(), 100, "{kind:?}");
    assert_eq!(reply.usage.output_tokens, 5, "{kind:?}");
}

fn assert_cache_key(kind: Kind, headers: &str, body: &Value) {
    if matches!(kind, Kind::OpenAi | Kind::Codex) {
        let key = body["prompt_cache_key"].as_str().unwrap();
        assert!(key.starts_with("spore-"));
        if kind == Kind::Codex {
            assert!(headers.contains(&format!("\r\nsession_id: {key}\r\n")));
        }
    } else {
        assert!(body.get("prompt_cache_key").is_none());
    }
}

fn assert_cache_control(kind: Kind, anthropic: bool, body: &Value) {
    if !anthropic {
        assert!(!body.to_string().contains("cache_control"), "{kind:?}");
        return;
    }
    let system = body["system"].as_array().unwrap();
    assert_eq!(
        system.last().unwrap()["cache_control"],
        json!({"type":"ephemeral"})
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type":"ephemeral"})
    );
}

#[tokio::test]
async fn api_and_subscription_routes_preserve_cache_fields_and_usage() {
    for (kind, responses) in [
        (Kind::OpenAi, false),
        (Kind::OpenAi, true),
        (Kind::Anthropic, false),
        (Kind::Claude, false),
        (Kind::Codex, true),
        (Kind::OpenCode, false),
        (Kind::OpenCodeGo, false),
    ] {
        let anthropic = matches!(kind, Kind::Anthropic | Kind::Claude);
        let response = fixture_response(kind, responses);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let captured = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (headers, body) = read_request(&mut socket).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            (headers, body)
        });
        let url = format!(
            "http://{address}/{}",
            if responses { "responses" } else { "stream" }
        );
        let provider = HttpProvider::new(
            kind,
            "fixture-model",
            Secret::new("fixture-key"),
            Some(&url),
            Some("fixture-account".into()),
        )
        .unwrap();
        let request = Request {
            system: "stable system".into(),
            messages: vec![Message::user("hello")].into(),
            tools: vec![],
            max_output_tokens: 64,
        };
        let (events, _receiver) = mpsc::channel(32);
        let reply = provider
            .stream(request, events, CancellationToken::new())
            .await
            .unwrap();
        let (headers, body) = captured.await.unwrap();
        assert_usage(kind, anthropic, &reply);
        assert_eq!(
            headers.contains("\r\nsession_id: spore-"),
            matches!(kind, Kind::Codex)
        );
        assert_eq!(
            headers.contains("\r\nx-opencode-session: spore-"),
            matches!(kind, Kind::OpenCodeGo)
        );
        assert_cache_key(kind, &headers, &body);
        assert_cache_control(kind, anthropic, &body);
        if matches!(kind, Kind::Anthropic) {
            assert!(headers.contains("\r\nx-api-key: fixture-key"));
        } else {
            assert!(headers.contains("\r\nauthorization: bearer fixture-key"));
        }
    }
}
