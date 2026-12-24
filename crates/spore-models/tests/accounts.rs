use serde_json::json;
use spore_models::{
    Message, ModelEvent, Reply, Request, ToolDefinition,
    auth::{Credential, CredentialStore, Health, HealthState, Secret, now},
    http::Kind,
    oauth::SubscriptionProvider,
    *,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

fn oauth(access: &str, refresh: &str) -> Credential {
    Credential::OAuth {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires_at: now() + 3600,
        account_id: None,
        org_id: None,
    }
}

fn store() -> (tempfile::TempDir, CredentialStore) {
    let root = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(root.path().join("auth.json"));
    (root, store)
}

#[test]
fn provider_keyed_store_migrates_to_stable_account_records() {
    let (root, store) = store();
    std::fs::write(
        store.path(),
        serde_json::to_vec(&json!({"claude": {"type": "o_auth", "access": "a", "refresh": "r", "expires_at": 0, "account_id": null}}))
            .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let first = store.accounts("claude").unwrap();
    assert_eq!(first.len(), 1);
    assert!(first[0].id.starts_with("account-"));
    assert_eq!(first[0].health, Health::default());
    // Identities stay stable across reads, before any write upgrades the file.
    assert_eq!(store.accounts("claude").unwrap()[0].id, first[0].id);
    assert!(store.get("claude").unwrap().is_some());
    store.select("claude", Some(&first[0].id)).unwrap();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(written["version"], 2);
    assert_eq!(written["selected"]["claude"], first[0].id);
    assert!(root.path().join("auth.json").exists());
}

#[test]
fn a_store_from_a_newer_writer_still_loads() {
    let (_root, store) = store();
    let at = now();
    let write = |value: serde_json::Value| {
        std::fs::write(store.path(), serde_json::to_vec(&value).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    };
    // A newer binary can add fields to the store while an older server process
    // still runs. The older reader must keep working instead of rejecting the
    // whole file as an invalid schema.
    write(json!({
        "version": 2,
        "future_top_level": true,
        "accounts": {"claude": [{
            "id": "account-0000000000000001",
            "label": "work",
            "credential": {"type": "api_key", "key": "fixture"},
            "last_used_at": 0,
            "future_account_field": 1,
            "health": {
                "state": "ok",
                "checked_at": at,
                "cooldown_until": 0,
                "remaining_percent": 40,
                "five_hour_percent": 20,
                "five_hour_at": at,
                "reset_at": at + 60,
                "future_health_field": "ignored"
            }
        }]},
        "selected": {"claude": "account-0000000000000001"}
    }));
    let accounts = store.accounts("claude").unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].health.reset_at, at + 60);
}

#[test]
fn selection_removal_and_health_are_bounded_and_never_expose_secrets() {
    let (_root, store) = store();
    let first = store
        .add_account(
            "openai-api",
            Credential::api_key("key-one"),
            Some("primary".into()),
        )
        .unwrap();
    let second = store
        .add_account("openai-api", Credential::api_key("key-two"), None)
        .unwrap();
    assert_ne!(first.id, second.id);
    store.select("openai-api", Some(&second.id)).unwrap();
    assert_eq!(
        store.selected_id("openai-api").unwrap().as_deref(),
        Some(second.id.as_str())
    );
    assert_eq!(
        store.active("openai-api", now()).unwrap().unwrap().id,
        second.id
    );
    store
        .set_health(
            "openai-api",
            &second.id,
            Health::quota("quota exhausted", now(), Some(0)),
        )
        .unwrap();
    // An exhausted selection falls back to another usable account.
    assert_eq!(
        store.active("openai-api", now()).unwrap().unwrap().id,
        first.id
    );
    let summaries = serde_json::to_string(&store.summaries("openai-api").unwrap()).unwrap();
    assert!(!summaries.contains("key-one") && !summaries.contains("key-two"));
    assert!(summaries.contains("quota"));
    let debug = format!("{:?}", store.accounts("openai-api").unwrap());
    assert!(!debug.contains("key-one") && debug.contains("[REDACTED]"));
    store.remove_account("openai-api", &first.id).unwrap();
    assert_eq!(store.accounts("openai-api").unwrap().len(), 1);
    // Removing the selected account clears the selection instead of pointing at nothing.
    store.remove_account("openai-api", &second.id).unwrap();
    assert_eq!(store.selected_id("openai-api").unwrap(), None);
    assert!(store.accounts("openai-api").unwrap().is_empty());
    assert!(
        store
            .set_health("openai-api", "account-missing", Health::ok(now()))
            .is_err()
    );
    assert!(store.select("openai-api", Some("account-missing")).is_err());
}

#[test]
fn account_pools_are_bounded_and_legacy_writes_replace_one_slot() {
    let (_root, store) = store();
    for index in 0..spore_models::auth::MAX_ACCOUNTS {
        store
            .add_account("claude", oauth(&format!("access-{index}"), "refresh"), None)
            .unwrap();
    }
    assert!(
        store
            .add_account("claude", oauth("extra", "refresh"), None)
            .is_err()
    );
    // The legacy write path must not create a ninth account.
    store.put("claude", oauth("replaced", "refresh")).unwrap();
    let accounts = store.accounts("claude").unwrap();
    assert_eq!(accounts.len(), spore_models::auth::MAX_ACCOUNTS);
    assert!(
        matches!(&accounts[0].credential, Credential::OAuth { access, .. } if access.expose() == "replaced")
    );
    assert!(
        store
            .add_account("claude", oauth("bad", "refresh"), Some("  ".into()))
            .is_err()
    );
    assert!(
        store
            .add_account("claude", oauth("bad", "refresh"), Some("x".repeat(200)))
            .is_err()
    );
}

#[test]
fn a_refresh_write_bound_to_an_old_identity_keeps_the_newer_credential() {
    let (_root, store) = store();
    let account = store
        .add_account("claude", oauth("access", "refresh-one"), None)
        .unwrap();
    let stale = account.credential.identity();
    let winner = oauth("access-new", "refresh-two");
    let applied = store
        .replace_refreshed("claude", &account.id, &stale, winner.clone())
        .unwrap();
    assert_eq!(applied.identity(), winner.identity());
    // A second writer with the old identity must not overwrite the winner.
    let late = store
        .replace_refreshed(
            "claude",
            &account.id,
            &stale,
            oauth("access-late", "refresh-three"),
        )
        .unwrap();
    assert_eq!(late.identity(), winner.identity());
    assert!(
        store
            .replace_refreshed("claude", "account-missing", &stale, winner)
            .is_err()
    );
}

#[test]
fn account_files_are_owner_only_and_versioned() {
    let (_root, store) = store();
    store.add_account("codex", oauth("a", "r"), None).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(store.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.accounts("codex").is_err());
    }
    let bytes =
        serde_json::to_vec(&json!({"version": 99, "accounts": {}, "selected": {}})).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(store.path(), bytes).unwrap();
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.accounts("codex").is_err());
    }
    #[cfg(not(unix))]
    let _ = bytes;
}

fn request() -> Request {
    Request {
        system: "test".into(),
        messages: vec![Message::user("read")].into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read".into(),
            parameters: json!({"type":"object"}),
        }],
        max_output_tokens: 100,
    }
}

fn stream_body() -> String {
    [
        json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|value| format!("data: {value}\r\n\r\n"))
    .collect()
}

/// Two connections: the first account is rejected with an explicit quota code.
async fn quota_then_success_endpoint(
    connections: usize,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut tokens = Vec::new();
        for attempt in 0..connections {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 65536];
            let read = socket.read(&mut buffer).await.unwrap();
            let text = String::from_utf8_lossy(&buffer[..read]).to_string();
            let token = text
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("authorization: bearer ")
                        .map(str::to_string)
                })
                .unwrap_or_default();
            tokens.push(token);
            if attempt == 0 {
                let body =
                    json!({"error":{"code":"insufficient_quota","message":"quota"}}).to_string();
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            } else {
                let body = stream_body();
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        }
        tokens
    });
    (url, task)
}

fn subscription(store: CredentialStore, url: &str, rotation: bool) -> SubscriptionProvider {
    SubscriptionProvider::new(Kind::Claude, "test".into(), store, Some(url.into()))
        .unwrap()
        .with_rotation(rotation)
}

async fn run(provider: &SubscriptionProvider) -> Result<Reply, ModelError> {
    let (events, _rx) = mpsc::channel::<ModelEvent>(16);
    provider
        .stream(request(), events, CancellationToken::new())
        .await
}

#[tokio::test]
async fn quota_rotation_uses_only_other_stored_accounts_of_the_same_route() {
    let (_root, store) = store();
    let first = store
        .add_account("claude", oauth("token-one", "r1"), None)
        .unwrap();
    store
        .add_account("claude", oauth("token-two", "r2"), None)
        .unwrap();
    // A different provider must never receive this request.
    store
        .add_account("codex", oauth("other-token", "r3"), None)
        .unwrap();
    let (url, endpoint) = quota_then_success_endpoint(2).await;
    run(&subscription(store.clone(), &url, true))
        .await
        .expect("rotation reaches the second account");
    let tokens = endpoint.await.unwrap();
    assert_eq!(tokens, ["token-one", "token-two"]);
    let health = store.accounts("claude").unwrap();
    assert_eq!(health[0].health.state, HealthState::Quota);
    assert_eq!(health[1].health.state, HealthState::Ok);
    // The exhausted account is no longer selected for the next request.
    let active = store.active("claude", now()).unwrap().unwrap();
    assert_ne!(active.id, first.id);
}

#[tokio::test]
async fn rotation_stays_off_without_opt_in_and_reports_the_quota_condition() {
    let (_root, store) = store();
    store
        .add_account("claude", oauth("token-one", "r1"), None)
        .unwrap();
    store
        .add_account("claude", oauth("token-two", "r2"), None)
        .unwrap();
    let (url, endpoint) = quota_then_success_endpoint(1).await;
    let error = run(&subscription(store.clone(), &url, false))
        .await
        .expect_err("rotation is opt-in");
    assert!(matches!(error, ModelError::Quota));
    let tokens = endpoint.await.unwrap();
    assert_eq!(tokens, ["token-one"]);
    for account in store.accounts("claude").unwrap() {
        assert_eq!(account.health.state, HealthState::Ok);
    }
}

#[tokio::test]
async fn a_removed_account_stops_the_request_without_switching_routes() {
    let (_root, store) = store();
    let account = store
        .add_account("claude", oauth("token-one", "r1"), None)
        .unwrap();
    store.remove_account("claude", &account.id).unwrap();
    let provider = subscription(store, "http://127.0.0.1:9/", false);
    let error = run(&provider).await.expect_err("no account remains");
    assert!(!error.to_string().contains("token-one"));
}

#[test]
fn nearly_exhausted_selected_account_yields_to_the_sibling_with_most_quota() {
    let (_root, store) = store();
    let ids: Vec<_> = ["one", "two", "three"]
        .into_iter()
        .map(|name| {
            store
                .add_account("claude", oauth(name, name), None)
                .unwrap()
                .id
        })
        .collect();
    let at = now();
    store.select("claude", Some(&ids[0])).unwrap();
    // Unknown quota keeps the selected account.
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, ids[0]);
    store.record_remaining("claude", &ids[0], 5, 0, at).unwrap();
    store
        .record_remaining("claude", &ids[1], 30, 0, at)
        .unwrap();
    store
        .record_remaining("claude", &ids[2], 70, 0, at)
        .unwrap();
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, ids[2]);
    // The stored selection is unchanged and old observations are ignored.
    assert_eq!(
        store.selected_id("claude").unwrap().as_deref(),
        Some(ids[0].as_str())
    );
    assert_eq!(
        store.active("claude", at + 3600).unwrap().unwrap().id,
        ids[0]
    );
    // With no healthier sibling, the selected account is still used.
    store.record_remaining("claude", &ids[1], 4, 0, at).unwrap();
    store.record_remaining("claude", &ids[2], 3, 0, at).unwrap();
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, ids[0]);
}

#[test]
fn reported_zero_remaining_blocks_the_account_and_providers_stay_separate() {
    let (_root, store) = store();
    let first = store
        .add_account("claude", oauth("a", "a"), None)
        .unwrap()
        .id;
    let second = store
        .add_account("claude", oauth("b", "b"), None)
        .unwrap()
        .id;
    let other = store
        .add_account("codex", oauth("c", "c"), None)
        .unwrap()
        .id;
    let at = now();
    store.record_remaining("claude", &first, 0, 0, at).unwrap();
    store
        .record_remaining("claude", "missing", 0, 0, at)
        .unwrap();
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, second);
    assert_eq!(store.active("codex", at).unwrap().unwrap().id, other);
    assert_eq!(
        store.accounts("claude").unwrap()[0].health.state,
        HealthState::Quota
    );
}

#[test]
fn weekly_or_monthly_window_nearly_empty_yields_even_when_5h_is_full() {
    let (_root, store) = store();
    let first = store.add_account("codex", oauth("a", "a"), None).unwrap();
    let second = store.add_account("codex", oauth("b", "b"), None).unwrap();
    let at = now();
    store.select("codex", Some(&first.id)).unwrap();
    // The reported minimum covers the 7d and 30d windows (3% left here).
    store.record_five_hour("codex", &first.id, 100, at).unwrap();
    store
        .record_remaining("codex", &first.id, 3, 0, at)
        .unwrap();
    assert_eq!(store.active("codex", at).unwrap().unwrap().id, second.id);
    // A healthy minimum keeps the selected account in use.
    store
        .record_remaining("codex", &first.id, 60, 0, at)
        .unwrap();
    assert_eq!(store.active("codex", at).unwrap().unwrap().id, first.id);
}

#[test]
fn exhausted_weekly_window_yields_to_a_sibling_until_reset() {
    let (_root, store) = store();
    let first = store.add_account("codex", oauth("a", "a"), None).unwrap();
    let second = store.add_account("codex", oauth("b", "b"), None).unwrap();
    let at = now();
    let reset = at + 7 * 24 * 3600;
    store.select("codex", Some(&first.id)).unwrap();
    // A full 5h window must not override an exhausted weekly window.
    store.record_five_hour("codex", &first.id, 100, at).unwrap();
    store
        .record_remaining("codex", &first.id, 0, reset, at)
        .unwrap();
    for when in [at, at + 901, at + 3600] {
        assert_eq!(store.active("codex", when).unwrap().unwrap().id, second.id);
        assert!(
            store
                .next_usable("codex", Some(&second.id), when)
                .unwrap()
                .is_none()
        );
    }
    store
        .record_remaining("codex", &second.id, 0, reset, at)
        .unwrap();
    for when in [at, at + 901, at + 3600] {
        assert!(store.active("codex", when).unwrap().is_none());
        assert!(!store.has_quota("codex", when).unwrap());
    }
    assert_eq!(
        store.active("codex", reset + 1).unwrap().unwrap().id,
        first.id
    );
}

#[tokio::test]
async fn an_exhausted_subscription_pool_reports_quota_without_a_request() {
    let (_root, store) = store();
    let at = now();
    for name in ["first", "second"] {
        let account = store
            .add_account("claude", oauth(name, name), None)
            .unwrap();
        store
            .record_remaining("claude", &account.id, 0, at + 3600, at)
            .unwrap();
    }
    let error = run(&subscription(store, "http://127.0.0.1:9/", true))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Quota), "{error}");
}

#[test]
fn exhausted_window_keeps_the_route_out_of_rotation_until_it_resets() {
    let (_root, store) = store();
    let id = store
        .add_account("codex", oauth("a", "a"), None)
        .unwrap()
        .id;
    let at = now();
    // The provider reports an empty 5h window that resets in an hour.
    store
        .record_remaining("codex", &id, 0, at + 3600, at)
        .unwrap();
    assert!(!store.has_quota("codex", at).unwrap());
    // The short cooldown lapses long before the window resets.
    assert!(!store.has_quota("codex", at + 901).unwrap());
    // A rejection keeps the known reset, so the route is not retried on every
    // cooldown while the window stays empty.
    store.mark_quota("codex", &id, at + 901).unwrap();
    assert!(!store.has_quota("codex", at + 1802).unwrap());
    // After the reported reset the route is offered again.
    assert!(store.has_quota("codex", at + 3601).unwrap());
    // A provider without stored accounts is left to the caller.
    assert!(store.has_quota("claude", at).unwrap());
}

#[test]
fn fresh_positive_quota_reopens_a_blocked_codex_route() {
    let (_root, store) = store();
    let id = store
        .add_account("codex", oauth("a", "a"), None)
        .unwrap()
        .id;
    let at = now();
    store
        .record_remaining("codex", &id, 0, at + 3600, at)
        .unwrap();
    assert!(!store.has_quota("codex", at).unwrap());
    store
        .record_remaining("codex", &id, 40, 0, at + 60)
        .unwrap();
    assert!(store.has_quota("codex", at + 60).unwrap());
}

#[test]
fn absurd_reset_times_do_not_park_a_route() {
    let (_root, store) = store();
    let id = store
        .add_account("codex", oauth("a", "a"), None)
        .unwrap()
        .id;
    let at = now();
    store
        .record_remaining("codex", &id, 0, u64::MAX, at)
        .unwrap();
    assert_eq!(store.accounts("codex").unwrap()[0].health.reset_at, 0);
    assert!(store.has_quota("codex", at + 901).unwrap());
}

#[test]
fn codex_summaries_show_the_token_email_and_labels_win() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let claims =
        URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/profile":{"email":"me@example.test"}}"#);
    let (_root, store) = store();
    let token = format!("h.{claims}.s");
    let account = store
        .add_account("codex", oauth(&token, "r"), None)
        .unwrap();
    let shown = |store: &CredentialStore| store.summaries("codex").unwrap()[0].label.clone();
    assert_eq!(shown(&store).as_deref(), Some("me@example.test"));
    store.label_if_empty("codex", &account.id, "Work").unwrap();
    assert_eq!(shown(&store).as_deref(), Some("Work"));
    store.label_if_empty("codex", &account.id, "Other").unwrap();
    assert_eq!(shown(&store).as_deref(), Some("Work"));
}

#[test]
fn touch_records_last_use_and_throttles_writes() {
    let (_root, store) = store();
    let id = store
        .add_account("codex", oauth("a", "a"), None)
        .unwrap()
        .id;
    assert_eq!(store.summaries("codex").unwrap()[0].last_used_at, 0);
    store.touch("codex", &id, 1_000).unwrap();
    store.touch("codex", &id, 1_030).unwrap();
    assert_eq!(store.summaries("codex").unwrap()[0].last_used_at, 1_000);
    store.touch("codex", &id, 1_100).unwrap();
    assert_eq!(store.summaries("codex").unwrap()[0].last_used_at, 1_100);
}

#[test]
fn subscription_models_report_catalog_limits() {
    use spore_models::{Provider, http::Kind, oauth::SubscriptionProvider};
    let (_root, store) = store();
    let provider =
        SubscriptionProvider::new(Kind::Codex, "gpt-6.1-sol".into(), store, None).unwrap();
    let info = provider.model();
    let catalog = spore_models::catalog::find(Kind::Codex, "gpt-6.1-sol").unwrap();
    assert_eq!(info.context_tokens, catalog.context_tokens);
    assert_eq!(info.output_tokens, catalog.output_tokens);
}

#[test]
fn five_hour_window_decides_the_pre_send_switch() {
    let (_root, store) = store();
    let ids: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|name| {
            store
                .add_account("claude", oauth(name, name), None)
                .unwrap()
                .id
        })
        .collect();
    let at = now();
    store.select("claude", Some(&ids[0])).unwrap();
    // A healthy weekly window does not hide an almost exhausted 5h window.
    store
        .record_remaining("claude", &ids[0], 40, 0, at)
        .unwrap();
    store.record_five_hour("claude", &ids[0], 3, at).unwrap();
    store.record_five_hour("claude", &ids[1], 60, at).unwrap();
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, ids[1]);
    // The stored selection is untouched by the yield.
    assert_eq!(
        store.selected_id("claude").unwrap().as_deref(),
        Some(ids[0].as_str())
    );
    // Above the threshold the selected account stays.
    store.record_five_hour("claude", &ids[0], 6, at).unwrap();
    assert_eq!(store.active("claude", at).unwrap().unwrap().id, ids[0]);
    // A stale 5h reading falls back to the reported minimum.
    store.record_five_hour("claude", &ids[0], 1, at).unwrap();
    store
        .record_remaining("claude", &ids[0], 80, 0, at + 3600)
        .unwrap();
    assert_eq!(
        store.active("claude", at + 3600).unwrap().unwrap().id,
        ids[0]
    );
}
