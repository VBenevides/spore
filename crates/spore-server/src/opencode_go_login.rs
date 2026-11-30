//! OpenCode Go device-code login for the server command surface.
//!
//! The flow only prints display values. Access and refresh tokens stay inside
//! [`Credential`] and the protected credential store.

use spore_harness::{config::Config, state::credential_store};
use spore_models::{
    auth::{Account, Credential},
    http::Kind,
    oauth::device::{DeviceFlow, DevicePoll},
};
use std::io::Write;
use tokio_util::sync::CancellationToken;

/// Run the OpenCode Go device login and persist the authorized OAuth account.
///
/// Existing `opencode-go` accounts, including API keys, are preserved. The new
/// OAuth account becomes the selected account for the provider.
pub async fn login_opencode_go(
    config: &Config,
    out: &mut impl Write,
    cancel: CancellationToken,
) -> Result<Credential, String> {
    let flow = DeviceFlow::opencode_go().map_err(|error| error.to_string())?;
    login_with_flow(config, &flow, out, cancel).await
}

/// Testable flow injection point. The production entry point above supplies the
/// real OpenCode Console transport.
pub async fn login_with_flow(
    config: &Config,
    flow: &DeviceFlow,
    out: &mut impl Write,
    cancel: CancellationToken,
) -> Result<Credential, String> {
    let mut authorization = flow
        .start(cancel.clone())
        .await
        .map_err(|error| error.to_string())?;
    writeln!(out, "OpenCode Go device login").map_err(|error| error.to_string())?;
    writeln!(out, "User code: {}", authorization.user_code()).map_err(|error| error.to_string())?;
    writeln!(
        out,
        "Complete login at: {}",
        authorization.verification_uri_complete()
    )
    .map_err(|error| error.to_string())?;
    out.flush().map_err(|error| error.to_string())?;

    let deadline = tokio::time::Instant::now() + authorization.expires_in();
    loop {
        if cancel.is_cancelled() {
            return Err("OpenCode Go login cancelled".into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(expired_message());
        }
        match flow
            .poll(&mut authorization, cancel.clone())
            .await
            .map_err(|error| error.to_string())?
        {
            DevicePoll::Pending | DevicePoll::SlowDown => {}
            DevicePoll::Authorized(credential) => {
                let account = persist_oauth(config, credential.clone())?;
                writeln!(out, "Signed in to OpenCode Go as account {}.", account.id)
                    .map_err(|error| error.to_string())?;
                out.flush().map_err(|error| error.to_string())?;
                return Ok(credential);
            }
            DevicePoll::Expired => return Err(expired_message()),
            DevicePoll::Denied => {
                return Err("OpenCode Go device authorization was denied".into());
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(expired_message());
        }
        let delay = authorization.interval().min(remaining);
        tokio::select! {
            _ = cancel.cancelled() => return Err("OpenCode Go login cancelled".into()),
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// Store OAuth as a separate account and select it without touching API keys.
fn persist_oauth(config: &Config, credential: Credential) -> Result<Account, String> {
    let store = credential_store(&config.state_dir);
    let provider = Kind::OpenCodeGo.credential_id();
    let account = store
        .upsert_account(provider, credential)
        .map_err(|error| error.to_string())?;
    store
        .select(provider, Some(&account.id))
        .map_err(|error| error.to_string())?;
    Ok(account)
}

fn expired_message() -> String {
    "OpenCode Go device code expired; restart the login".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::Value;
    use spore_models::{
        ModelError,
        auth::{Secret, now},
        oauth::device::{DeviceHttp, DeviceHttpResponse},
    };
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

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
            authorization: &Secret,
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
    fn config(root: &std::path::Path) -> Config {
        Config {
            state_dir: root.to_owned(),
            ..Config::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn pending_then_success_prints_display_values_without_tokens() {
        let fixture = Fixture::new([
            START,
            (400, r#"{"error":"authorization_pending"}"#),
            AUTHORIZED,
            USER,
            ORGS,
        ]);
        let flow = fixture_flow(&fixture);
        let root = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let credential = login_with_flow(
            &config(root.path()),
            &flow,
            &mut out,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let Credential::OAuth {
            access, refresh, ..
        } = &credential
        else {
            panic!("expected OAuth credential");
        };
        assert_eq!(access.expose(), "access-secret");
        assert_eq!(refresh.expose(), "refresh-secret");
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("ABCD-EFGH"));
        assert!(text.contains("https://console.test/device?code=ABCD-EFGH"));
        assert!(!text.contains("access-secret"));
        assert!(!text.contains("refresh-secret"));
        assert!(!text.contains("device-secret"));
        assert_eq!(fixture.requests().len(), 3);
        assert_eq!(fixture.gets.lock().unwrap().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn authorized_login_preserves_api_key_and_selects_oauth() {
        let fixture = Fixture::new([START, AUTHORIZED, USER, ORGS]);
        let flow = fixture_flow(&fixture);
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let store = credential_store(&config.state_dir);
        let api_key = store
            .upsert_account(
                Kind::OpenCodeGo.credential_id(),
                Credential::api_key("existing-api-key"),
            )
            .unwrap();

        let mut out = Vec::new();
        login_with_flow(&config, &flow, &mut out, CancellationToken::new())
            .await
            .unwrap();

        let accounts = store.accounts(Kind::OpenCodeGo.credential_id()).unwrap();
        assert_eq!(accounts.len(), 2);
        let preserved = accounts.iter().find(|account| account.id == api_key.id);
        assert!(preserved.is_some_and(|account| {
            matches!(
                &account.credential,
                Credential::ApiKey { key } if key.expose() == "existing-api-key"
            )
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
        let active = store
            .active(Kind::OpenCodeGo.credential_id(), now())
            .unwrap()
            .expect("active account");
        assert_eq!(active.id, oauth.id);
        assert!(matches!(
            active.credential,
            Credential::OAuth {
                ref access,
                ref account_id,
                ref org_id,
                ..
            } if access.expose() == "access-secret"
                && account_id.as_deref() == Some("user_01M7XEY7380F0GRSX7H2A94MG4")
                && org_id.as_deref() == Some("org_01M7XEY73XVE0AAG9FKERSCERN")
        ));
        assert!(preserved.is_some_and(|account| {
            matches!(&account.credential, Credential::ApiKey { key } if key.expose() != "access-secret")
        }));
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&oauth.id));
        assert!(!text.contains("access-secret"));
        assert!(!text.contains("refresh-secret"));
        assert!(!text.contains("existing-api-key"));
        let requests = fixture.requests();
        assert_eq!(
            requests[0].0,
            "https://console.test/console/auth/device/code"
        );
        assert_eq!(
            requests[1].0,
            "https://console.test/console/auth/device/token"
        );
        assert_eq!(
            requests[1].1["grant_type"],
            "urn:ietf:params:oauth:grant-type:device_code"
        );
        assert_eq!(requests[1].1["device_code"], "device-secret");
        let gets = fixture.gets.lock().unwrap().clone();
        assert_eq!(gets.len(), 2);
        assert_eq!(
            gets[0],
            (
                "https://console.test/console/api/user".into(),
                "access-secret".into()
            )
        );
        assert_eq!(gets[1].0, "https://console.test/console/api/orgs");
    }

    #[tokio::test(start_paused = true)]
    async fn legacy_nested_user_and_org_payloads_are_still_accepted() {
        let fixture = Fixture::new([
            START,
            AUTHORIZED,
            (200, r#"{"user":{"id":"user-1"}}"#),
            (200, r#"{"orgs":[{"id":"org-1","name":"Only"}]}"#),
        ]);
        let root = tempfile::tempdir().unwrap();
        let credential = login_with_flow(
            &config(root.path()),
            &fixture_flow(&fixture),
            &mut Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(matches!(
            credential,
            Credential::OAuth {
                ref account_id,
                ref org_id,
                ..
            } if account_id.as_deref() == Some("user-1")
                && org_id.as_deref() == Some("org-1")
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn expired_and_denied_are_reported_without_provider_text() {
        let expired = Fixture::new([START, (400, r#"{"error":"expired_token"}"#)]);
        let root = tempfile::tempdir().unwrap();
        let error = login_with_flow(
            &config(root.path()),
            &fixture_flow(&expired),
            &mut Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(error.contains("expired"));

        let denied = Fixture::new([START, (400, r#"{"error":"access_denied"}"#)]);
        let error = login_with_flow(
            &config(root.path()),
            &fixture_flow(&denied),
            &mut Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(error.contains("denied"));
    }

    #[test]
    fn oauth_secret_identity_is_not_an_api_key_identity() {
        assert_ne!(
            Credential::api_key("same").identity(),
            Credential::OAuth {
                access: Secret::new("same"),
                refresh: Secret::new("same"),
                expires_at: 0,
                account_id: None,
                org_id: None,
            }
            .identity()
        );
    }
}
