//! Stored catalog additions. The overlay is process-wide, so this binary only
//! uses model identities that no other test uses.
use serde_json::{Value, json};
use spore_harness::{
    config::Config,
    model_catalog::{self, FILE, REFRESH_INTERVAL_SECONDS, Stored, VERSION},
    state::credential_store,
};
use spore_models::{
    auth::{Credential, Health, now},
    catalog,
    http::Kind,
    remote::Source,
};
use std::path::Path;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

const OPENAI: Source = Source {
    id: "openai",
    routes: &[Kind::OpenAi],
};
const GO: Source = Source {
    id: "opencode-go",
    routes: &[Kind::OpenCodeGo],
};

fn state_dir() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn entry(provider: &str, id: &str, api: &str) -> Value {
    json!({
        "id": id,
        "name": format!("Added {id}"),
        "type": "chat",
        "provider": provider,
        "api": api,
        "reasoning": true,
        "contextWindow": 300_000,
        "maxTokens": 32_000,
        "thinkingLevelMap": {"off": null, "low": "low", "high": "high"},
    })
}

/// Answer each request in order and report the request lines and headers.
async fn server(
    answers: Vec<(u16, Option<&'static str>, String)>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/api/models/providers",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, etag, body) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 65536];
            let read = socket.read(&mut buffer).await.unwrap();
            requests.push(String::from_utf8_lossy(&buffer[..read]).to_string());
            let etag = etag.map_or(String::new(), |etag| format!("ETag: {etag}\r\n"));
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
        requests
    });
    (base, task)
}

fn stored(state: &Path) -> model_catalog::Store {
    model_catalog::load(state)
}

#[tokio::test]
async fn a_refresh_stores_and_applies_only_models_the_bundle_lacks() {
    let state = state_dir();
    let bundled = catalog::models()
        .iter()
        .find(|model| model.provider == Kind::OpenAi)
        .unwrap()
        .id
        .clone();
    let body = json!([
        entry("openai", "store-new-a", "openai-responses"),
        entry("openai", &bundled, "openai-responses"),
    ])
    .to_string();
    let (base, task) = server(vec![(200, Some("\"e1\""), body)]).await;
    let outcome = model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        false,
        CancellationToken::new(),
    )
    .await;
    assert_eq!((outcome.checked, outcome.added), (1, 1), "{outcome:?}");
    assert!(outcome.failed.is_empty());
    let found = catalog::find(Kind::OpenAi, "store-new-a").unwrap();
    assert_eq!(found.context_tokens, 300_000);
    let saved = stored(state.path());
    assert_eq!(saved.version, VERSION);
    let source = &saved.sources["openai"];
    assert_eq!(source.etag.as_deref(), Some("\"e1\""));
    assert_eq!(
        source.models.len(),
        1,
        "a bundled model is not stored twice"
    );
    assert_eq!(source.models[0].id, "store-new-a");
    assert!(source.checked_at > 0);
    task.await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(state.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "the store must be private");
    }
    let text = std::fs::read_to_string(state.path().join(FILE)).unwrap();
    assert!(
        !text.contains("baseUrl") && !text.contains("http"),
        "{text}"
    );
}

#[tokio::test]
async fn the_next_start_applies_stored_models_without_the_network() {
    let state = state_dir();
    let body = json!([entry("openai", "store-offline-a", "openai-responses")]).to_string();
    let (base, _task) = server(vec![(200, None, body)]).await;
    model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        false,
        CancellationToken::new(),
    )
    .await;
    assert!(catalog::find(Kind::OpenAi, "store-offline-a").is_some());
    // A new process would start with an empty overlay. Applying twice adds nothing.
    assert_eq!(model_catalog::apply(state.path()), 0);
    assert!(catalog::find(Kind::OpenAi, "store-offline-a").is_some());
}

#[tokio::test]
async fn a_fresh_check_is_skipped_and_a_forced_check_sends_the_etag() {
    let state = state_dir();
    let body = json!([entry("openai", "store-fresh-a", "openai-responses")]).to_string();
    let (base, task) = server(vec![
        (200, Some("\"v1\""), body),
        (304, None, String::new()),
    ])
    .await;
    let token = CancellationToken::new();
    model_catalog::refresh(state.path(), &base, &[OPENAI], false, token.clone()).await;
    // Within the interval nothing is asked, so the second server answer is unused.
    let skipped =
        model_catalog::refresh(state.path(), &base, &[OPENAI], false, token.clone()).await;
    assert_eq!(skipped.checked, 0);
    let forced = model_catalog::refresh(state.path(), &base, &[OPENAI], true, token).await;
    assert_eq!((forced.checked, forced.failed.len()), (1, 0), "{forced:?}");
    let requests = task.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("if-none-match: \"v1\"")
    );
    let source = &stored(state.path()).sources["openai"];
    assert_eq!(source.models.len(), 1, "a 304 keeps the stored list");
    assert_eq!(source.etag.as_deref(), Some("\"v1\""));
}

#[tokio::test]
async fn an_old_check_is_asked_again() {
    let state = state_dir();
    let mut store = model_catalog::Store {
        version: VERSION,
        ..Default::default()
    };
    store.sources.insert(
        "openai".into(),
        Stored {
            checked_at: now() - REFRESH_INTERVAL_SECONDS - 1,
            etag: Some("\"old\"".into()),
            models: vec![],
        },
    );
    std::fs::write(state.path().join(FILE), serde_json::to_vec(&store).unwrap()).unwrap();
    let (base, task) = server(vec![(304, None, String::new())]).await;
    let outcome = model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        false,
        CancellationToken::new(),
    )
    .await;
    assert_eq!((outcome.checked, outcome.failed.len()), (1, 0));
    assert!(
        task.await.unwrap()[0]
            .to_ascii_lowercase()
            .contains("if-none-match: \"old\"")
    );
    assert!(stored(state.path()).sources["openai"].checked_at >= now() - 5);
}

#[tokio::test]
async fn a_model_the_provider_drops_stays_stored_and_a_changed_model_updates() {
    let state = state_dir();
    let mut first = entry("openai", "store-keep-a", "openai-responses");
    let second = entry("openai", "store-keep-b", "openai-responses");
    let (base, _task) = server(vec![(
        200,
        Some("\"a\""),
        json!([first, second]).to_string(),
    )])
    .await;
    model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        true,
        CancellationToken::new(),
    )
    .await;
    first["contextWindow"] = json!(500_000);
    let (base, _task) = server(vec![(200, Some("\"b\""), json!([first]).to_string())]).await;
    model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        true,
        CancellationToken::new(),
    )
    .await;
    let models = &stored(state.path()).sources["openai"].models;
    let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(
        ids,
        ["store-keep-a", "store-keep-b"],
        "a dropped model stays"
    );
    assert_eq!(models[0].context_tokens, 500_000, "a changed model updates");
    // The running process keeps the first accepted limits for a model it has.
    assert!(catalog::find(Kind::OpenAi, "store-keep-b").is_some());
}

#[tokio::test]
async fn a_failed_source_leaves_stored_data_and_does_not_block_the_next() {
    let state = state_dir();
    let good = json!([entry("openai", "store-fail-a", "openai-responses")]).to_string();
    let (base, _task) = server(vec![(200, Some("\"g\""), good)]).await;
    model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        true,
        CancellationToken::new(),
    )
    .await;
    let before = std::fs::read(state.path().join(FILE)).unwrap();
    let go = json!([entry("opencode-go", "store-fail-go", "openai-completions")]).to_string();
    let (base, _task) = server(vec![(500, None, "{}".into()), (200, Some("\"go\""), go)]).await;
    let outcome = model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI, GO],
        true,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(outcome.checked, 2);
    assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
    assert!(outcome.failed[0].starts_with("openai: "));
    assert!(!outcome.failed[0].contains("http"), "{outcome:?}");
    let after = stored(state.path());
    assert_eq!(after.sources["openai"].models.len(), 1);
    assert_eq!(after.sources["opencode-go"].models[0].api, "openai-chat");
    assert_ne!(before, std::fs::read(state.path().join(FILE)).unwrap());
    assert!(catalog::find(Kind::OpenCodeGo, "store-fail-go").is_some());
}

#[tokio::test]
async fn a_hostile_answer_never_replaces_a_stored_list() {
    let state = state_dir();
    let good = json!([entry("openai", "store-safe-a", "openai-responses")]).to_string();
    let (base, _task) = server(vec![(200, Some("\"g\""), good)]).await;
    model_catalog::refresh(
        state.path(),
        &base,
        &[OPENAI],
        true,
        CancellationToken::new(),
    )
    .await;
    let before = std::fs::read(state.path().join(FILE)).unwrap();
    for body in ["[]", "{}", "not json", "[{\"type\":\"image\"}]"] {
        let (base, _task) = server(vec![(200, Some("\"bad\""), body.into())]).await;
        let outcome = model_catalog::refresh(
            state.path(),
            &base,
            &[OPENAI],
            true,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(outcome.failed.len(), 1, "{body}");
    }
    assert_eq!(before, std::fs::read(state.path().join(FILE)).unwrap());
}

#[test]
fn a_corrupt_oversized_or_foreign_store_is_ignored() {
    let state = state_dir();
    let file = state.path().join(FILE);
    for bytes in [
        b"not json".to_vec(),
        b"{\"version\":99,\"sources\":{}}".to_vec(),
        b"{\"version\":1,\"sources\":{},\"extra\":1}".to_vec(),
        vec![b' '; 3 * 1024 * 1024],
    ] {
        std::fs::write(&file, bytes).unwrap();
        assert!(stored(state.path()).sources.is_empty());
        assert_eq!(model_catalog::apply(state.path()), 0);
    }
    std::fs::remove_file(&file).unwrap();
    assert!(stored(state.path()).sources.is_empty());
}

#[test]
fn a_hand_edited_store_cannot_widen_limits_or_change_a_transport() {
    let state = state_dir();
    let good = |id: &str| {
        json!({
            "provider": "open_ai", "id": id, "name": "Edited", "api": "openai-responses",
            "context_tokens": 300000, "output_tokens": 1000,
        })
    };
    let mut wide = good("store-edit-wide");
    wide["context_tokens"] = json!(900_000_000);
    let mut wire = good("store-edit-wire");
    wire["api"] = json!("anthropic-messages");
    let mut swapped = good("store-edit-route");
    swapped["provider"] = json!("codex");
    let mut inverted = good("store-edit-inverted");
    inverted["output_tokens"] = json!(400_000);
    let file = json!({
        "version": 1,
        "sources": {"openai": {
            "checked_at": 1,
            "models": [good("store-edit-good"), wide, wire, swapped, inverted],
        }},
    });
    std::fs::write(state.path().join(FILE), file.to_string()).unwrap();
    assert_eq!(model_catalog::apply(state.path()), 1);
    assert!(catalog::find(Kind::OpenAi, "store-edit-good").is_some());
    for id in ["wide", "wire", "route", "inverted"] {
        let id = format!("store-edit-{id}");
        assert!(catalog::find(Kind::OpenAi, &id).is_none(), "{id}");
        assert!(catalog::find(Kind::Codex, &id).is_none(), "{id}");
    }
}

#[test]
fn refresh_settings_are_read_literally() {
    for on in [
        None,
        Some(""),
        Some("1"),
        Some("on"),
        Some("true"),
        Some("yes"),
    ] {
        assert!(model_catalog::enabled_for(on), "{on:?}");
    }
    for off in ["0", "off", "OFF", "false", "False", " no "] {
        assert!(!model_catalog::enabled_for(Some(off)), "{off}");
    }
}

#[test]
fn no_refresh_starts_for_fixtures_or_read_only_hosts() {
    let state = state_dir();
    let base = Config {
        state_dir: state.path().to_path_buf(),
        ..Default::default()
    };
    let scripted = Config {
        script: Some("fixture.json".into()),
        ..base.clone()
    };
    let mut read_only = base;
    read_only.force_read_only_host("inspection");
    assert!(!model_catalog::start_refresh(&scripted));
    assert!(!model_catalog::start_refresh(&read_only));
}

#[test]
fn only_routes_with_an_account_or_key_are_asked() {
    let state = state_dir();
    let asked = |state: &Path| -> Vec<&'static str> {
        model_catalog::configured_sources(state)
            .iter()
            .map(|source| source.id)
            .collect()
    };
    // An environment key can configure a route, so only check what it cannot.
    let from_environment =
        |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !from_environment("OPENCODE_GO_API_KEY") {
        assert!(!asked(state.path()).contains(&"opencode-go"));
    }
    credential_store(state.path())
        .upsert_account(
            Kind::OpenCodeGo.credential_id(),
            Credential::api_key("fixture-key"),
        )
        .unwrap();
    assert!(asked(state.path()).contains(&"opencode-go"));
    // A stored key for one route never configures another source.
    if !from_environment("OPENAI_API_KEY") {
        assert!(!asked(state.path()).contains(&"openai"));
    }
    if !from_environment("ANTHROPIC_API_KEY") {
        assert!(!asked(state.path()).contains(&"anthropic"));
    }
    // The stored key never reaches the store file.
    assert!(!state.path().join(FILE).exists());
}

#[test]
fn an_account_out_of_quota_still_counts_as_configured() {
    // The request carries no credential, so quota state is irrelevant to it.
    // A Codex account that is blocked until its window resets must still be asked.
    let state = state_dir();
    let store = credential_store(state.path());
    let id = Kind::Codex.credential_id();
    let account = store
        .upsert_account(id, Credential::api_key("fixture-key"))
        .unwrap()
        .id;
    store
        .set_health(
            id,
            &account,
            Health {
                reset_at: now() + 3 * 24 * 60 * 60,
                ..Health::quota("quota exhausted", now(), Some(0))
            },
        )
        .unwrap();
    assert!(
        store.active(id, now()).unwrap().is_none(),
        "the fixture must be unusable for requests"
    );
    let asked: Vec<_> = model_catalog::configured_sources(state.path())
        .iter()
        .map(|source| source.id)
        .collect();
    assert!(asked.contains(&"openai-codex"), "{asked:?}");
    let from_environment =
        |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !from_environment("ANTHROPIC_API_KEY") {
        assert!(!asked.contains(&"anthropic"), "{asked:?}");
    }
}
