use super::*;
use async_trait::async_trait;
use serde_json::{Value, json};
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
        url: &Url,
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
        url: &Url,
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

fn flow(fixture: &Arc<Fixture>) -> DeviceFlow {
    DeviceFlow::with_http("https://console.test/console", fixture.clone()).unwrap()
}

fn authorization() -> DeviceAuthorization {
    parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri_complete":"https://console.test/device?code=ABCD-EFGH","expires_in":300,"interval":5}"#,
    )
    .unwrap()
}

fn previous() -> Credential {
    Credential::OAuth {
        access: Secret::new("old-access"),
        refresh: Secret::new("old-refresh"),
        expires_at: 1,
        account_id: Some("account-old".into()),
        org_id: Some("org-old".into()),
    }
}

async fn pending_then_slow_down() -> (Arc<Fixture>, DeviceFlow, DeviceAuthorization) {
    let fixture = Fixture::new([
        (
            400,
            r#"{"error":"authorization_pending","error_description":"not yet"}"#,
        ),
        (400, r#"{"error":"slow_down"}"#),
    ]);
    let flow = flow(&fixture);
    let auth = authorization();
    (fixture, flow, auth)
}

#[tokio::test]
async fn start_posts_the_known_request_and_bounds_the_authorization() {
    let fixture = Fixture::new([(
        200,
        r#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri_complete":"https://console.test/device?code=ABCD-EFGH","expires_in":99999,"interval":1}"#,
    )]);
    let authorization = flow(&fixture)
        .start(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(authorization.user_code(), "ABCD-EFGH");
    assert_eq!(
        authorization.verification_uri_complete(),
        "https://console.test/device?code=ABCD-EFGH"
    );
    assert_eq!(authorization.expires_in(), MAX_DEVICE_CODE_LIFETIME);
    assert_eq!(authorization.interval(), Duration::from_secs(1));
    let requests = fixture.requests();
    assert_eq!(
        requests[0].0,
        "https://console.test/console/auth/device/code"
    );
    assert_eq!(
        requests[0].1,
        json!({"client_id": OPENCODE_CLIENT_ID, "supports_org_scope": true})
    );
    let debug = format!("{authorization:?}");
    assert!(!debug.contains("device-secret"));
    assert!(!debug.contains("ABCD-EFGH"));
    assert!(!debug.contains("verification_uri_complete\": \"https"));
}

#[tokio::test]
async fn start_resolves_upstream_relative_verification_urls_against_the_server() {
    let fixture = Fixture::new([(
        200,
        r#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"/console/device","verification_uri_complete":"/console/device?client_id=opencode-cli&user_code=ABCD-EFGH","expires_in":300,"interval":1}"#,
    )]);
    let authorization = flow(&fixture)
        .start(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        authorization.verification_uri_complete(),
        "https://console.test/console/device?client_id=opencode-cli&user_code=ABCD-EFGH"
    );
}

#[test]
fn plain_verification_uri_gets_the_user_code_appended_and_encoded() {
    let authorization = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"AB CD/EF","verification_uri":"https://console.test/device?x=1","expires_in":300}"#,
    )
    .unwrap();
    assert_eq!(
        authorization.verification_uri_complete(),
        "https://console.test/device?x=1&user_code=AB+CD%2FEF"
    );
}

#[test]
fn verification_url_alias_and_existing_user_code_are_accepted() {
    let alias = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_url":"https://console.test/device","expires_in":300}"#,
    )
    .unwrap();
    assert_eq!(
        alias.verification_uri_complete(),
        "https://console.test/device?user_code=ABCD-EFGH"
    );
    let existing = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"https://console.test/device?user_code=ALREADY&client_id=opencode-cli","expires_in":300}"#,
    )
    .unwrap();
    assert_eq!(
        existing.verification_uri_complete(),
        "https://console.test/device?user_code=ALREADY&client_id=opencode-cli"
    );
    assert_eq!(
        existing
            .verification_uri_complete()
            .matches("user_code=")
            .count(),
        1
    );
}

#[test]
fn invalid_empty_and_unsafe_verification_urls_are_rejected_or_fall_back() {
    let missing = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"","verification_url":"","expires_in":300}"#,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        missing,
        "provider failed: OpenCode response has no verification URL"
    );
    let malformed = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"http://[::1","expires_in":300}"#,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        malformed,
        "provider failed: OpenCode response verification URL is invalid"
    );
    let unsafe_scheme = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"javascript:alert(1)","expires_in":300}"#,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        unsafe_scheme,
        "provider failed: OpenCode response verification URL must use HTTP or HTTPS"
    );
    let credentials = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"https://user:pass@console.test/device","expires_in":300}"#,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        credentials,
        "provider failed: OpenCode response verification URL must not contain credentials"
    );
    let fallback = parse_device_code(
        br#"{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri_complete":"javascript:alert(1)","verification_uri":"https://console.test/device","expires_in":300}"#,
    )
    .unwrap();
    assert_eq!(
        fallback.verification_uri_complete(),
        "https://console.test/device?user_code=ABCD-EFGH"
    );
}

#[tokio::test]
async fn pending_keeps_polling_and_slow_down_adds_five_seconds() {
    let (_fixture, flow, mut authorization) = pending_then_slow_down().await;
    let pending = flow
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(pending, DevicePoll::Pending));
    assert_eq!(authorization.interval(), Duration::from_secs(5));
    let slow = flow
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(slow, DevicePoll::SlowDown));
    assert_eq!(authorization.interval(), Duration::from_secs(10));
    assert!(!slow.is_terminal());
}

#[tokio::test]
async fn successful_poll_returns_shared_oauth_shape_without_leaking_tokens() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600,"token_type":"Bearer","accountId":"token-account","org_id":"org-1"}"#,
        ),
        (
            200,
            r#"{"id":"account-1","email":"hidden@example.test","name":null,"role":"user"}"#,
        ),
        (
            200,
            r#"[{"id":"org-1","name":"One","avatarUrl":null,"blocked":false},{"id":"org-2","name":"Two","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let mut authorization = authorization();
    let poll = flow(&fixture)
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap();
    let DevicePoll::Authorized(credential) = &poll else {
        panic!("expected authorization");
    };
    let Credential::OAuth {
        access,
        refresh,
        expires_at,
        account_id,
        org_id,
    } = credential
    else {
        panic!("expected OAuth credential");
    };
    assert_eq!(access.expose(), "access-secret");
    assert_eq!(refresh.expose(), "refresh-secret");
    assert_eq!(account_id.as_deref(), Some("account-1"));
    assert_eq!(org_id.as_deref(), Some("org-1"));
    assert!(*expires_at > crate::auth::now());
    let debug = format!("{poll:?}");
    assert!(!debug.contains("access-secret"));
    assert!(!debug.contains("refresh-secret"));
    let requests = fixture.requests();
    assert_eq!(
        requests[0].0,
        "https://console.test/console/auth/device/token"
    );
    assert_eq!(requests[0].1["grant_type"], DEVICE_CODE_GRANT);
    assert_eq!(requests[0].1["device_code"], "device-secret");
    assert_eq!(requests[0].1["client_id"], OPENCODE_CLIENT_ID);
    let gets = fixture.gets();
    assert_eq!(gets.len(), 2);
    assert_eq!(gets[0].0, "https://console.test/console/api/user");
    assert_eq!(gets[0].1, "access-secret");
    assert_eq!(gets[1].0, "https://console.test/console/api/orgs");
    assert_eq!(gets[1].1, "access-secret");
    assert!(!format!("{gets:?}").contains("refresh-secret"));
}

#[tokio::test]
async fn token_without_org_uses_the_single_available_organization_and_user_id() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600,"accountId":"token-account"}"#,
        ),
        (
            200,
            r#"{"id":"user_01M7XEY7380F0GRSX7H2A94MG4","email":"user@example.test","name":null,"role":"user"}"#,
        ),
        (
            200,
            r#"[{"id":"org_01M7XEY73XVE0AAG9FKERSCERN","name":"Personal","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let mut authorization = authorization();
    let DevicePoll::Authorized(credential) = flow(&fixture)
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!("expected authorization");
    };
    let Credential::OAuth {
        account_id, org_id, ..
    } = credential
    else {
        panic!("expected OAuth credential");
    };
    assert_eq!(
        account_id.as_deref(),
        Some("user_01M7XEY7380F0GRSX7H2A94MG4")
    );
    assert_eq!(org_id.as_deref(), Some("org_01M7XEY73XVE0AAG9FKERSCERN"));
}

#[tokio::test]
async fn token_without_org_and_multiple_organizations_fails_clearly() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600}"#,
        ),
        (
            200,
            r#"{"id":"user_01M7XEY7380F0GRSX7H2A94MG4","email":"user@example.test","name":null,"role":"user"}"#,
        ),
        (
            200,
            r#"[{"id":"org-1","name":"One","avatarUrl":null,"blocked":false},{"id":"org-2","name":"Two","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let mut authorization = authorization();
    let error = flow(&fixture)
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("multiple organizations"), "{error}");
}

#[tokio::test]
async fn token_scoped_to_an_unknown_organization_fails_clearly() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600,"org_id":"missing-org"}"#,
        ),
        (
            200,
            r#"{"id":"user_01M7XEY7380F0GRSX7H2A94MG4","email":"user@example.test","name":null,"role":"user"}"#,
        ),
        (
            200,
            r#"[{"id":"org-1","name":"One","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let mut authorization = authorization();
    let error = flow(&fixture)
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not available"), "{error}");
    assert!(!error.contains("access-secret"));
}

#[test]
fn user_and_organization_payloads_are_parsed_and_bounded() {
    // Live Console API: the user object is flat.
    assert_eq!(
        parse_user_id(
            br#"{"id":"user_01M7XEY7380F0GRSX7H2A94MG4","email":"user@example.test","name":null,"role":"user"}"#
        )
        .unwrap(),
        "user_01M7XEY7380F0GRSX7H2A94MG4"
    );
    // Compatibility: older fixtures/proxies wrap the user under `user`.
    assert_eq!(
        parse_user_id(br#"{"user":{"id":"account-1"}}"#).unwrap(),
        "account-1"
    );
    // Flat wins when both shapes are present.
    assert_eq!(
        parse_user_id(br#"{"id":"flat-id","user":{"id":"nested-id"}}"#).unwrap(),
        "flat-id"
    );
    assert_eq!(
        parse_user_id(br#"{"user":{}}"#).unwrap_err().to_string(),
        "provider failed: OpenCode user response has no account id"
    );
    assert_eq!(
        parse_user_id(br#"{"email":"user@example.test"}"#)
            .unwrap_err()
            .to_string(),
        "provider failed: OpenCode user response has no account id"
    );
    assert_eq!(
        parse_user_id(br#"{"id":""}"#).unwrap_err().to_string(),
        "provider failed: OpenCode user response has no account id"
    );
    assert_eq!(
        parse_user_id(br#"{"id":"bad\nid"}"#)
            .unwrap_err()
            .to_string(),
        "provider failed: OpenCode user response account id is invalid"
    );
    assert!(parse_user_id(br#"{"id":42}"#).is_err());

    // Live Console API: organizations are a bare array with the live fields.
    let live_orgs = parse_orgs(
        br#"[{"id":"org_01M7XEY73XVE0AAG9FKERSCERN","name":"Personal","avatarUrl":null,"blocked":false}]"#,
    )
    .unwrap();
    assert_eq!(
        live_orgs,
        vec![OrgScope {
            id: "org_01M7XEY73XVE0AAG9FKERSCERN".into(),
            name: Some("Personal".into())
        }]
    );
    let orgs = parse_orgs(
        br#"{"orgs":[{"id":"org-1","name":"One"},{"id":"org-2"},{"id":"org-1","name":"duplicate"}]}"#,
    )
    .unwrap();
    assert_eq!(
        orgs,
        vec![
            OrgScope {
                id: "org-1".into(),
                name: Some("One".into())
            },
            OrgScope {
                id: "org-2".into(),
                name: None
            }
        ]
    );
    assert!(parse_orgs(br#"[{"name":"missing id"}]"#).is_err());
    assert!(parse_orgs(br#"[{"id":"bad\nid"}]"#).is_err());
    assert!(parse_orgs(br#"{"orgs":[{"name":"missing id"}]}"#).is_err());
    assert!(parse_orgs(br#"{"not_orgs":[]}"#).is_err());
    assert_eq!(
        select_org(None, &orgs).unwrap_err().to_string(),
        "provider failed: OpenCode account belongs to multiple organizations and the authorization was not scoped to one; re-run login"
    );
    assert_eq!(
        select_org(Some("org-2"), &orgs).unwrap(),
        "org-2".to_string()
    );
}

#[test]
fn org_id_aliases_are_parsed_and_refresh_preserves_the_previous_org() {
    for key in ["org_id", "orgId", "orgID"] {
        let body = json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "expires_in": 3600,
            key: "org-1"
        })
        .to_string();
        let DevicePoll::Authorized(credential) = parse_device_token(body.as_bytes(), None).unwrap()
        else {
            panic!("expected authorization");
        };
        let Credential::OAuth { org_id, .. } = credential else {
            panic!("expected OAuth credential");
        };
        assert_eq!(org_id.as_deref(), Some("org-1"), "{key}");
    }
    let DevicePoll::Authorized(credential) = parse_device_token(
        br#"{"access_token":"new","expires_in":3600}"#,
        Some(&previous()),
    )
    .unwrap() else {
        panic!("expected authorization");
    };
    let Credential::OAuth { org_id, .. } = credential else {
        panic!("expected OAuth credential");
    };
    assert_eq!(org_id.as_deref(), Some("org-old"));
}

#[tokio::test]
async fn terminal_provider_codes_are_classified_and_provider_text_is_not_surfaced() {
    let fixture = Fixture::new([
        (400, r#"{"error":"expired_token"}"#),
        (400, r#"{"error":"access_denied"}"#),
        (
            400,
            r#"{"error":"unexpected","error_description":"private-provider-text"}"#,
        ),
    ]);
    let flow = flow(&fixture);
    let mut authorization = authorization();
    let expired = flow
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(expired, DevicePoll::Expired));
    assert!(expired.is_terminal());
    let denied = flow
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(denied, DevicePoll::Denied));
    let error = flow
        .poll(&mut authorization, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("private-provider-text"));
}

#[tokio::test]
async fn refresh_uses_the_known_grant_and_keeps_a_missing_refresh_token() {
    let fixture = Fixture::new([(
        200,
        r#"{"access_token":"new-access","expires_in":3600,"token_type":"Bearer"}"#,
    )]);
    let credential = flow(&fixture)
        .refresh(&previous(), CancellationToken::new())
        .await
        .unwrap();
    let Credential::OAuth {
        access,
        refresh,
        account_id,
        org_id,
        ..
    } = credential
    else {
        panic!("expected OAuth credential");
    };
    assert_eq!(access.expose(), "new-access");
    assert_eq!(refresh.expose(), "old-refresh");
    assert_eq!(account_id.as_deref(), Some("account-old"));
    assert_eq!(org_id.as_deref(), Some("org-old"));
    let requests = fixture.requests();
    assert_eq!(
        requests[0].0,
        "https://console.test/console/auth/device/token"
    );
    assert_eq!(requests[0].1["grant_type"], "refresh_token");
    assert_eq!(requests[0].1["refresh_token"], "old-refresh");
    assert_eq!(requests[0].1["client_id"], OPENCODE_CLIENT_ID);
}

#[tokio::test]
async fn refresh_preserves_an_unchanged_org_without_refetching_orgs() {
    let fixture = Fixture::new([(
        200,
        r#"{"access_token":"new-access","expires_in":3600,"org_id":"org-old"}"#,
    )]);
    let credential = flow(&fixture)
        .refresh(&previous(), CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        credential,
        Credential::OAuth { ref org_id, .. } if org_id.as_deref() == Some("org-old")
    ));
    assert!(fixture.gets().is_empty());
}

#[tokio::test]
async fn refresh_updates_a_changed_org_only_after_verifying_it() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"new-access","expires_in":3600,"org_id":"org-new"}"#,
        ),
        (
            200,
            r#"[{"id":"org-old","name":"Old","avatarUrl":null,"blocked":false},{"id":"org-new","name":"New","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let credential = flow(&fixture)
        .refresh(&previous(), CancellationToken::new())
        .await
        .unwrap();
    let Credential::OAuth {
        access,
        refresh,
        account_id,
        org_id,
        ..
    } = credential
    else {
        panic!("expected OAuth credential");
    };
    assert_eq!(access.expose(), "new-access");
    assert_eq!(refresh.expose(), "old-refresh");
    assert_eq!(account_id.as_deref(), Some("account-old"));
    assert_eq!(org_id.as_deref(), Some("org-new"));
    let gets = fixture.gets();
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].0, "https://console.test/console/api/orgs");
    assert_eq!(gets[0].1, "new-access");
}

#[tokio::test]
async fn refresh_rejects_a_changed_org_that_is_not_available() {
    let fixture = Fixture::new([
        (
            200,
            r#"{"access_token":"new-access","expires_in":3600,"org_id":"org-missing"}"#,
        ),
        (
            200,
            r#"[{"id":"org-old","name":"Old","avatarUrl":null,"blocked":false}]"#,
        ),
    ]);
    let error = flow(&fixture)
        .refresh(&previous(), CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not available"), "{error}");
    assert!(!error.contains("new-access"));
    assert!(!error.contains("old-refresh"));
}

#[test]
fn malformed_and_oversized_payloads_are_rejected_without_echoing_them() {
    let error = parse_device_token(br#"{"access_token":"private-token","#, None)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("private-token"));
    let oversized = vec![b' '; MAX_DEVICE_RESPONSE_BYTES + 1];
    let error = parse_device_code(&oversized).unwrap_err().to_string();
    assert!(!error.contains("  "));
    let error = parse_device_token(
        br#"{"error":"unexpected","error_description":"private-token"}"#,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains("private-token"));
}

#[test]
fn only_opencode_go_advertises_device_login_and_other_kinds_are_refused() {
    assert!(Kind::OpenCodeGo.supports_device_login());
    for kind in [
        Kind::OpenAi,
        Kind::Anthropic,
        Kind::Codex,
        Kind::Claude,
        Kind::OpenCode,
    ] {
        assert!(!kind.supports_device_login());
        assert!(DeviceFlow::for_kind(kind).is_err());
    }
    assert!(DeviceFlow::for_kind(Kind::OpenCodeGo).is_ok());
}

#[test]
fn refresh_requires_oauth_and_rejects_implausible_expiry() {
    let error = parse_refresh_token(
        br#"{"access_token":"access","refresh_token":"refresh","expires_in":999999999}"#,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains("access"));
    assert!(!error.contains("refresh"));
    assert!(parse_refresh_token(br#"{"access_token":"a"}"#, None).is_err());
}
