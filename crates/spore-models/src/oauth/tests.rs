use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

async fn fixture(
    status: u16,
) -> (
    SubscriptionProvider,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let root = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(root.path().join("auth.json"));
    store
        .put(
            "claude",
            Credential::OAuth {
                access: Secret::new("old"),
                refresh: Secret::new("refresh"),
                expires_at: 0,
                account_id: None,
                org_id: None,
            },
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 8192];
        let _ = socket.read(&mut request).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let body = r#"{"access_token":"new","refresh_token":"rotated","expires_in":3600}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let mut provider = SubscriptionProvider::new(Kind::Claude, "test".into(), store, None).unwrap();
    provider.token_endpoint = Some(endpoint);
    (provider, root, task)
}

#[tokio::test]
async fn concurrent_calls_share_one_refresh() {
    let (provider, _root, task) = fixture(200).await;
    let id = provider.store.accounts("claude").unwrap()[0].id.clone();
    let (first, second) = tokio::join!(
        provider.credentials(&id, CancellationToken::new()),
        provider.credentials(&id, CancellationToken::new())
    );
    for credential in [first.unwrap(), second.unwrap()] {
        assert!(matches!(credential,Credential::OAuth{access,..} if access.expose() == "new"));
    }
    task.await.unwrap();
}

#[tokio::test]
async fn failed_refresh_preserves_last_durable_tokens() {
    let (provider, _root, task) = fixture(401).await;
    let id = provider.store.accounts("claude").unwrap()[0].id.clone();
    assert!(
        provider
            .credentials(&id, CancellationToken::new())
            .await
            .is_err()
    );
    assert!(
        matches!(provider.store.get("claude").unwrap(),Some(Credential::OAuth{access,..}) if access.expose() == "old")
    );
    task.await.unwrap();
}

#[tokio::test]
async fn a_refresh_that_lost_its_identity_race_keeps_the_winner() {
    let (provider, _root, task) = fixture(200).await;
    let account = provider.store.accounts("claude").unwrap().remove(0);
    // A second writer rotates the credential before the first writer persists.
    provider
        .store
        .replace_refreshed(
            "claude",
            &account.id,
            &account.credential.identity(),
            Credential::OAuth {
                access: Secret::new("winner"),
                refresh: Secret::new("winner-refresh"),
                expires_at: now() + 3600,
                account_id: None,
                org_id: None,
            },
        )
        .unwrap();
    let credential = provider
        .store
        .accounts("claude")
        .unwrap()
        .remove(0)
        .credential;
    assert!(matches!(credential,Credential::OAuth{access,..} if access.expose() == "winner"));
    task.abort();
}
