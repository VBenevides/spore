use serde_json::json;
use spore_models::{auth::*, http::Kind, oauth::*};
use tokio_util::sync::CancellationToken;

#[test]
fn authorization_uses_pkce_and_rejects_missing_or_mismatched_state() {
    for kind in [Kind::Claude, Kind::Codex] {
        let flow = OAuthFlow::begin(kind).unwrap();
        let url = reqwest::Url::parse(flow.authorization_url()).unwrap();
        let fields = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(fields["code_challenge_method"], "S256");
        assert!(flow.validate_input("code#wrong-state").is_err());
        assert!(flow.validate_input("code-only").is_err());
        let input = format!("code#{}", fields["state"]);
        assert_eq!(flow.validate_input(&input).unwrap(), "code");
    }
}

#[test]
fn malformed_tokens_cannot_replace_stored_credentials() {
    assert!(parse_tokens(Kind::Claude, &json!({"access_token":"fake"}), None).is_err());
    let token = parse_tokens(
        Kind::Claude,
        &json!({"access_token":"fake","refresh_token":"refresh","expires_in":3600}),
        None,
    )
    .unwrap();
    assert!(matches!(token, Credential::OAuth { .. }));
}

#[tokio::test]
async fn cancellation_stops_login_without_a_network_request() {
    let flow = OAuthFlow::begin(Kind::Claude).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(flow.exchange("not-a-code", cancel).await.is_err());
}
