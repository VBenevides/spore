use spore_models::{auth::Secret, http::*, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

fn header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(": "))
    })
}

async fn capture(kind: Kind, org_id: Option<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let (headers_tx, headers_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = vec![];
        let mut buffer = [0; 4096];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buffer[..count]);
        }
        let _ = headers_tx.send(String::from_utf8(bytes).unwrap().to_lowercase());
    });
    let provider = HttpProvider::new(
        kind,
        "kimi-k3",
        Secret::new("fixture-key"),
        Some(&endpoint),
        None,
    )
    .unwrap()
    .with_org_id(org_id);
    let (tx, _rx) = mpsc::channel(8);
    let _ = provider
        .stream(
            Request {
                system: "test".into(),
                messages: vec![Message::user("hello"), Message::user("again")].into(),
                tools: vec![],
                max_output_tokens: 10,
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    headers_rx.await.unwrap()
}

#[tokio::test]
async fn opencode_go_headers_are_org_scoped_and_stable() {
    let oauth = capture(Kind::OpenCodeGo, Some("org-1".into())).await;
    assert!(oauth.contains("authorization: bearer fixture-key"));
    assert_eq!(header(&oauth, "x-org-id"), Some("org-1"));
    assert_eq!(header(&oauth, "x-opencode-client"), Some("spore"));
    let session = header(&oauth, "x-opencode-session").unwrap();
    assert!(session.starts_with("spore-"));
    assert!(!oauth.contains("x-opencode-request"));
    let repeat = capture(Kind::OpenCodeGo, Some("org-1".into())).await;
    assert_eq!(header(&repeat, "x-opencode-session"), Some(session));

    let api_key = capture(Kind::OpenCodeGo, None).await;
    assert!(api_key.contains("authorization: bearer fixture-key"));
    assert!(header(&api_key, "x-org-id").is_none());
    assert_eq!(header(&api_key, "x-opencode-client"), Some("spore"));

    for kind in [Kind::OpenCode, Kind::OpenAi] {
        let other = capture(kind, Some("org-1".into())).await;
        assert!(!other.contains("x-org-id"));
        assert!(!other.contains("x-opencode-client"));
        assert!(!other.contains("x-opencode-session"));
        assert!(!other.contains("x-opencode-request"));
    }
}

#[tokio::test]
async fn each_authentication_route_uses_only_its_own_headers() {
    for kind in [Kind::OpenAi, Kind::Anthropic, Kind::Codex, Kind::Claude] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let (headers_tx, headers_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = vec![];
            let mut buffer = [0; 4096];
            while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            let headers = String::from_utf8(bytes).unwrap().to_lowercase();
            let _ = headers_tx.send(headers);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        let provider = HttpProvider::new(
            kind,
            "test",
            Secret::new("fake-fixture-key"),
            Some(&endpoint),
            Some("fixture-account".into()),
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel(8);
        let _ = provider
            .stream(
                Request {
                    system: "test".into(),
                    messages: vec![Message::user("hello")].into(),
                    tools: vec![],
                    max_output_tokens: 10,
                },
                tx,
                CancellationToken::new(),
            )
            .await;
        let headers = headers_rx.await.unwrap();
        if kind == Kind::Anthropic {
            assert!(headers.contains("x-api-key: fake-fixture-key"));
            assert!(!headers.contains("authorization:"));
        } else {
            assert!(headers.contains("authorization: bearer fake-fixture-key"));
            assert!(!headers.contains("x-api-key:"));
        }
        if kind == Kind::Claude {
            assert!(headers.contains("claude-cli/2.1.322"));
            assert!(headers.contains("oauth-2025-04-20"));
        }
        if kind == Kind::Codex {
            assert!(headers.contains("chatgpt-account-id: fixture-account"));
        }
    }
}
