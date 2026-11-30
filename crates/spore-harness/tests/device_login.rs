use async_trait::async_trait;
use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, state::credential_store};
use spore_models::{
    ModelError,
    auth::Credential,
    http::Kind,
    oauth::device::{DeviceFlow, DeviceHttp, DeviceHttpResponse},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

struct Fixture {
    responses: Mutex<VecDeque<(u16, Vec<u8>)>>,
    requests: Mutex<Vec<(String, Value)>>,
    gets: Mutex<Vec<(String, String)>>,
}
impl Fixture {
    fn new(responses: impl IntoIterator<Item = (u16, &'static str)>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(
                responses
                    .into_iter()
                    .map(|(status, body)| (status, body.as_bytes().to_vec()))
                    .collect(),
            ),
            requests: Mutex::new(Vec::new()),
            gets: Mutex::new(Vec::new()),
        })
    }
    fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
    fn gets(&self) -> Vec<(String, String)> {
        self.gets.lock().unwrap().clone()
    }
    fn next(&self) -> (u16, Vec<u8>) {
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("fixture response")
    }
}
#[async_trait]
impl DeviceHttp for Fixture {
    async fn post_json(
        &self,
        url: &reqwest::Url,
        body: &Value,
        _cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        self.requests
            .lock()
            .unwrap()
            .push((url.to_string(), body.clone()));
        let (status, body) = self.next();
        Ok(DeviceHttpResponse::new(status, body))
    }
    async fn get_json(
        &self,
        url: &reqwest::Url,
        authorization: &spore_models::auth::Secret,
        _cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        self.gets
            .lock()
            .unwrap()
            .push((url.to_string(), authorization.expose().to_owned()));
        let (status, body) = self.next();
        Ok(DeviceHttpResponse::new(status, body))
    }
}

const START: (u16, &str) = (
    200,
    r#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri_complete":"https://console.test/device?code=ABCD-EFGH","expires_in":300,"interval":1}"#,
);
const AUTHORIZED: (u16, &str) = (
    200,
    r#"{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600,"token_type":"Bearer","accountId":"token-account"}"#,
);
const USER: (u16, &str) = (
    200,
    r#"{"id":"user_01M7XEY7380F0GRSX7H2A94MG4","email":"user@example.test","name":null,"role":"user"}"#,
);
const ORGS: (u16, &str) = (
    200,
    r#"[{"id":"org_01M7XEY73XVE0AAG9FKERSCERN","name":"Personal","avatarUrl":null,"blocked":false}]"#,
);

fn fixture_flow(fixture: &Arc<Fixture>) -> DeviceFlow {
    DeviceFlow::with_http("https://console.test/console", fixture.clone()).unwrap()
}

async fn open(root: &std::path::Path) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn device_challenge_pending_then_authorized_selects_oauth_and_keeps_api_key() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let store = credential_store(&root.path().join("state"));
    let api_key = store
        .upsert_account(
            Kind::OpenCodeGo.credential_id(),
            Credential::api_key("existing-api-key"),
        )
        .unwrap();

    let fixture = Fixture::new([
        START,
        (400, r#"{"error":"authorization_pending"}"#),
        AUTHORIZED,
        USER,
        ORGS,
    ]);
    let challenge = app
        .begin_login_with_device("opencode-go", fixture_flow(&fixture))
        .await
        .unwrap();

    assert_eq!(challenge["provider"], "opencode-go");
    assert_eq!(challenge["method"], "device");
    assert_eq!(
        challenge["url"],
        "https://console.test/device?code=ABCD-EFGH"
    );
    assert_eq!(challenge["user_code"], "ABCD-EFGH");
    assert_eq!(challenge["interval"], 1);
    assert_eq!(challenge["expires_in"], 300);
    let challenge_text = challenge.to_string();
    assert!(!challenge_text.contains("device-secret"));
    assert!(!challenge_text.contains("access-secret"));

    let pending = app
        .poll_login_device(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["provider"], "opencode-go");

    let success = app
        .poll_login_device(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(success["status"], "success");
    assert_eq!(success["provider"], "opencode-go");
    assert!(
        success["message"]
            .as_str()
            .unwrap()
            .contains("subscription")
    );
    assert!(!success.to_string().contains("access-secret"));

    let accounts = store.accounts(Kind::OpenCodeGo.credential_id()).unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().any(|account| {
        account.id == api_key.id
            && matches!(&account.credential, Credential::ApiKey { key } if key.expose() == "existing-api-key")
    }));
    let oauth = accounts
        .iter()
        .find(|account| matches!(account.credential, Credential::OAuth { .. }))
        .expect("OAuth account");
    assert_eq!(
        store
            .selected_id(Kind::OpenCodeGo.credential_id())
            .unwrap()
            .as_deref(),
        Some(oauth.id.as_str())
    );
    assert!(matches!(
        &oauth.credential,
        Credential::OAuth {
            access,
            account_id,
            org_id,
            ..
        } if access.expose() == "access-secret"
            && account_id.as_deref() == Some("user_01M7XEY7380F0GRSX7H2A94MG4")
            && org_id.as_deref() == Some("org_01M7XEY73XVE0AAG9FKERSCERN")
    ));
    let gets = fixture.gets();
    assert_eq!(gets.len(), 2);
    assert_eq!(gets[0].0, "https://console.test/console/api/user");
    assert_eq!(gets[0].1, "access-secret");
    assert_eq!(gets[1].0, "https://console.test/console/api/orgs");
    assert_eq!(gets[1].1, "access-secret");

    let models = app.list_models().unwrap();
    assert!(models.iter().any(|model| {
        model["provider"] == "opencode-go"
            && model["label"]
                .as_str()
                .is_some_and(|label| label.contains("subscription"))
    }));
    assert_eq!(fixture.requests().len(), 3);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn device_expired_and_denied_are_terminal_and_do_not_leak_provider_text() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;

    let denied_fixture = Fixture::new([
        START,
        (
            400,
            r#"{"error":"access_denied","error_description":"private-provider-text"}"#,
        ),
    ]);
    app.begin_login_with_device("opencode-go", fixture_flow(&denied_fixture))
        .await
        .unwrap();
    let denied = app
        .poll_login_device(CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(denied.contains("denied"));
    assert!(!denied.contains("private-provider-text"));

    let expired_fixture = Fixture::new([START, (400, r#"{"error":"expired_token"}"#)]);
    app.begin_login_with_device("opencode-go", fixture_flow(&expired_fixture))
        .await
        .unwrap();
    let expired = app
        .poll_login_device(CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(expired.contains("expired"));

    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn complete_device_login_polls_through_pending_to_success() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let fixture = Fixture::new([
        START,
        (400, r#"{"error":"authorization_pending"}"#),
        AUTHORIZED,
        USER,
        ORGS,
    ]);
    app.begin_login_with_device("opencode-go", fixture_flow(&fixture))
        .await
        .unwrap();
    let result = app
        .complete_login_device(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], "success");
    assert_eq!(fixture.requests().len(), 3);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn device_login_still_accepts_legacy_nested_user_and_org_payloads() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let fixture = Fixture::new([
        START,
        AUTHORIZED,
        (200, r#"{"user":{"id":"user-1"}}"#),
        (200, r#"{"orgs":[{"id":"org-1","name":"Only"}]}"#),
    ]);
    app.begin_login_with_device("opencode-go", fixture_flow(&fixture))
        .await
        .unwrap();
    let result = app
        .complete_login_device(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], "success");
    let store = credential_store(&root.path().join("state"));
    let accounts = store.accounts(Kind::OpenCodeGo.credential_id()).unwrap();
    let oauth = accounts
        .iter()
        .find(|account| matches!(account.credential, Credential::OAuth { .. }))
        .expect("OAuth account");
    assert!(matches!(
        &oauth.credential,
        Credential::OAuth {
            account_id,
            org_id,
            ..
        } if account_id.as_deref() == Some("user-1")
            && org_id.as_deref() == Some("org-1")
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn device_login_rejects_api_key_input_and_is_cancellable() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let fixture = Fixture::new([START]);
    app.begin_login_with_device("opencode-go", fixture_flow(&fixture))
        .await
        .unwrap();
    assert!(
        app.finish_login("not-used", CancellationToken::new())
            .await
            .is_err()
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        app.poll_login_device(cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancel")
    );
    app.cancel_login().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn non_device_providers_cannot_be_given_a_device_flow() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let fixture = Fixture::new([START]);
    let error = app
        .begin_login_with_device("opencode", fixture_flow(&fixture))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("device"));
    app.shutdown().await.unwrap();
}

#[test]
fn challenge_has_no_secret_and_oauth_identity_is_distinct() {
    let challenge = json!({
        "provider": "opencode-go",
        "method": "device",
        "url": "https://console.test/device?code=ABCD-EFGH",
        "user_code": "ABCD-EFGH",
        "expires_in": 300
    });
    assert!(!challenge.to_string().contains("device-secret"));
    assert_ne!(
        Credential::api_key("same").identity(),
        Credential::OAuth {
            access: spore_models::auth::Secret::new("same"),
            refresh: spore_models::auth::Secret::new("same"),
            expires_at: 0,
            account_id: None,
            org_id: None,
        }
        .identity()
    );
}

#[tokio::test]
async fn successful_go_login_invalidates_the_model_cache_before_listing() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0);
            bytes.extend_from_slice(&buffer[..read]);
        }
        let body = r#"{"data":[{"id":"deepseek-v4.1-flash"},{"id":"glm-5"}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).to_string()
    });
    let mut app = Application::open(
        Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            endpoint: Some(endpoint),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    // A fresh cache still names only the old identity; login must invalidate it.
    let cache = json!({"version":1,"routes":{"opencode-go":{"fetched_at":spore_models::auth::now(),"models":[{"id":"old-model","created":null}]}}});
    std::fs::write(
        root.path().join("state/model-discovery.json"),
        cache.to_string(),
    )
    .unwrap();
    let fixture = Fixture::new([START, AUTHORIZED, USER, ORGS]);
    app.begin_login_with_device("opencode-go", fixture_flow(&fixture))
        .await
        .unwrap();
    let success = app
        .poll_login_device(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(success["status"], "success");
    let (models, app) = tokio::task::spawn_blocking(move || {
        let models = app.list_models().unwrap();
        (models, app)
    })
    .await
    .unwrap();
    assert!(models.iter().any(|model| {
        model["provider"] == "opencode-go" && model["id"] == "deepseek-v4.1-flash"
    }));
    assert!(
        !models
            .iter()
            .any(|model| model["provider"] == "opencode-go" && model["id"] == "old-model")
    );
    let request = server.await.unwrap().to_lowercase();
    assert!(request.contains("authorization: bearer access-secret"));
    let mut app = app;
    app.shutdown().await.unwrap();
}
