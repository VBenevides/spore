use serde_json::{Value, json};
use spore_models::{
    Provider,
    auth::Secret,
    catalog::{self, CatalogModel},
    http::{HttpProvider, Kind},
    remote::{self, Fetched, Source},
};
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
const ANTHROPIC: Source = Source {
    id: "anthropic",
    routes: &[Kind::Claude, Kind::Anthropic],
};

fn entry(provider: &str, id: &str, api: &str) -> Value {
    json!({
        "id": id,
        "name": format!("Model {id}"),
        "type": "chat",
        "provider": provider,
        "api": api,
        "baseUrl": "https://ignored.example/v1",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 1, "output": 2},
        "contextWindow": 400_000,
        "maxTokens": 64_000,
        "thinkingLevelMap": {"off": null, "low": "low", "high": "high", "xhigh": "xhigh"},
    })
}

fn parse(source: &Source, value: &Value) -> Result<Vec<CatalogModel>, spore_models::ModelError> {
    remote::parse(source, &serde_json::to_vec(value).unwrap())
}

#[test]
fn every_public_list_shape_is_read_and_only_chat_models_survive() {
    let chat = entry("openai", "shape-a", "openai-responses");
    let mut image = entry("openai", "shape-image", "openai-responses");
    image["type"] = json!("image");
    let list = json!([chat, image]);
    let wrapped = json!({"models": [chat, image]});
    let keyed = json!({"chat:shape-a": chat, "chat:shape-image": image});
    for body in [list, wrapped, keyed] {
        let models = parse(&OPENAI, &body).unwrap();
        assert_eq!(models.len(), 1, "{body}");
        assert_eq!(models[0].id, "shape-a");
        assert_eq!(models[0].provider, Kind::OpenAi);
        assert_eq!(models[0].api, "openai-responses");
        assert_eq!(models[0].context_tokens, 400_000);
        assert_eq!(models[0].output_tokens, 64_000);
        assert!(models[0].reasoning);
        // Pi spells the lowest level "off". The catalog reads it as "none".
        assert_eq!(models[0].thinking_level_map["off"], None);
        // "off": null removes none. Unlisted lower levels keep their own names.
        assert_eq!(
            catalog::reasoning_levels(&models[0]),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
    }
}

#[test]
fn one_public_list_feeds_every_route_of_its_source() {
    let body = json!([entry("anthropic", "feeds-a", "anthropic-messages")]);
    let models = parse(&ANTHROPIC, &body).unwrap();
    let routes: Vec<_> = models.iter().map(|model| model.provider).collect();
    assert_eq!(routes, [Kind::Claude, Kind::Anthropic]);
}

#[test]
fn every_opencode_go_transport_becomes_chat_completions() {
    let body = json!([
        entry("opencode-go", "go-a", "anthropic-messages"),
        entry("opencode-go", "go-b", "google-generative-ai"),
        entry("opencode-go", "go-c", "openai-completions"),
        entry("opencode-go", "go-d", "openai-responses"),
        entry("opencode-go", "go-e", "typesafe-system-one"),
    ]);
    let models = parse(&GO, &body).unwrap();
    assert_eq!(models.len(), 4);
    assert!(models.iter().all(|model| model.api == "openai-chat"));
}

#[test]
fn unsafe_entries_are_dropped_one_by_one() {
    let mut cases = Vec::new();
    for (label, change) in [
        ("provider", json!({"provider": "other"})),
        ("transport", json!({"api": "unknown"})),
        ("context type", json!({"contextWindow": "400000"})),
        ("context floor", json!({"contextWindow": 10})),
        ("context ceiling", json!({"contextWindow": 20_000_000})),
        ("output zero", json!({"maxTokens": 0})),
        ("output above context", json!({"maxTokens": 500_000})),
        ("control name", json!({"name": "bad\u{1b}[2Jname"})),
        ("empty name", json!({"name": ""})),
        ("long name", json!({"name": "n".repeat(129)})),
        ("space in id", json!({"id": "has space"})),
        ("quote in id", json!({"id": "has\"quote"})),
        ("reasoning type", json!({"reasoning": "yes"})),
        ("level value", json!({"thinkingLevelMap": {"low": 7}})),
        (
            "long level",
            json!({"thinkingLevelMap": {"low": "x".repeat(65)}}),
        ),
        (
            "compat type",
            json!({"compat": {"forceAdaptiveThinking": "yes"}}),
        ),
    ] {
        let mut model = entry("openai", "unsafe-a", "openai-responses");
        model
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        cases.push((label, model));
    }
    let good = entry("openai", "unsafe-good", "openai-responses");
    for (label, bad) in cases {
        let models = parse(&OPENAI, &json!([bad, good])).unwrap();
        assert_eq!(models.len(), 1, "{label} must be dropped alone");
        assert_eq!(models[0].id, "unsafe-good", "{label}");
    }
}

#[test]
fn a_key_that_disagrees_with_the_id_is_dropped() {
    let body = json!({"chat:other": entry("openai", "keyed-a", "openai-responses")});
    assert!(parse(&OPENAI, &body).is_err());
}

#[test]
fn empty_hostile_and_oversized_lists_are_errors() {
    for body in [
        json!([]),
        json!({}),
        json!("text"),
        json!(7),
        json!([{"type": "image"}]),
    ] {
        assert!(parse(&OPENAI, &body).is_err(), "{body}");
    }
    assert!(remote::parse(&OPENAI, b"not json").is_err());
    let many: Vec<_> = (0..=remote::MAX_ENTRIES)
        .map(|index| entry("openai", &format!("many-{index}"), "openai-responses"))
        .collect();
    assert!(parse(&OPENAI, &json!(many)).is_err());
}

#[test]
fn duplicate_ids_keep_the_first_entry() {
    let mut second = entry("openai", "dup-a", "openai-responses");
    second["contextWindow"] = json!(8192);
    let models = parse(
        &OPENAI,
        &json!([entry("openai", "dup-a", "openai-responses"), second]),
    )
    .unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].context_tokens, 400_000);
}

fn extra(id: &str) -> CatalogModel {
    parse(&OPENAI, &json!([entry("openai", id, "openai-responses")]))
        .unwrap()
        .remove(0)
}

#[test]
fn an_added_model_resolves_limits_reasoning_and_transport() {
    assert!(catalog::find(Kind::OpenAi, "extend-a").is_none());
    assert_eq!(catalog::extend([extra("extend-a")]), 1);
    let found = catalog::find(Kind::OpenAi, "extend-a").unwrap();
    assert_eq!(found.context_tokens, 400_000);
    assert!(catalog::all().iter().any(|model| model.id == "extend-a"));
    assert!(catalog::extra().iter().any(|model| model.id == "extend-a"));
    let limits = catalog::limits(Kind::OpenAi, "extend-a").unwrap();
    assert_eq!(
        (limits.context_tokens, limits.output_tokens),
        (400_000, 64_000)
    );
    assert_eq!(limits.api, "openai-responses");
    // Another route never sees it.
    assert!(catalog::find(Kind::Codex, "extend-a").is_none());
    let provider =
        HttpProvider::new(Kind::OpenAi, "extend-a", Secret::new("fixture"), None, None).unwrap();
    assert_eq!(provider.model().context_tokens, 400_000);
    assert_eq!(provider.model().output_tokens, 64_000);
    assert_eq!(provider.reasoning_levels().len(), 5);
}

#[test]
fn the_bundle_wins_and_repeats_are_ignored() {
    let bundled = catalog::models()
        .iter()
        .find(|model| model.provider == Kind::OpenAi)
        .unwrap();
    let mut clash = extra("clash-a");
    clash.id = bundled.id.clone();
    clash.context_tokens = 2_000_000;
    assert_eq!(catalog::extend([clash]), 0);
    assert_eq!(
        catalog::find(Kind::OpenAi, &bundled.id)
            .unwrap()
            .context_tokens,
        bundled.context_tokens
    );
    assert_eq!(catalog::extend([extra("repeat-a")]), 1);
    assert_eq!(catalog::extend([extra("repeat-a")]), 0);
}

#[test]
fn a_model_that_fails_validation_is_never_added() {
    let mut wrong_transport = extra("invalid-a");
    wrong_transport.api = "anthropic-messages".into();
    let mut too_big = extra("invalid-b");
    too_big.output_tokens = too_big.context_tokens + 1;
    let mut huge = extra("invalid-c");
    huge.context_tokens = 50_000_000;
    huge.output_tokens = 1_000;
    let mut codex_route = extra("invalid-d");
    codex_route.provider = Kind::Codex;
    let mut compatible = extra("invalid-e");
    compatible.provider = Kind::OpenAiCompatible;
    let mut control = extra("invalid-f");
    control.name = "line\nbreak".into();
    let mut level = extra("invalid-g");
    level.thinking_level_map.insert("ultra".into(), None);
    assert_eq!(
        catalog::extend([
            wrong_transport,
            too_big,
            huge,
            codex_route,
            compatible,
            control,
            level
        ]),
        0
    );
    for letter in 'a'..='g' {
        assert!(catalog::find(Kind::OpenAi, &format!("invalid-{letter}")).is_none());
    }
}

/// One scripted answer: a status, extra headers, and a body.
type Answer = (u16, Vec<(&'static str, String)>, String);

async fn server(answers: Vec<Answer>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/api/models/providers",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, headers, body) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 65536];
            let read = socket.read(&mut buffer).await.unwrap();
            requests.push(String::from_utf8_lossy(&buffer[..read]).to_string());
            let mut head = format!(
                "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (name, value) in headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            socket
                .write_all(format!("{head}\r\n{body}").as_bytes())
                .await
                .unwrap();
        }
        requests
    });
    (base, task)
}

#[tokio::test]
async fn a_fetch_sends_no_credential_and_a_matching_etag_answers_not_modified() {
    let body = json!([entry("openai", "fetch-a", "openai-responses")]).to_string();
    let (base, task) = server(vec![
        (200, vec![("ETag", "W/\"v1\"".into())], body),
        (304, vec![], String::new()),
    ])
    .await;
    let first = remote::fetch(&base, &OPENAI, None, CancellationToken::new())
        .await
        .unwrap();
    let Fetched::Updated { etag, models } = first else {
        panic!("first request must return the list");
    };
    assert_eq!(etag.as_deref(), Some("W/\"v1\""));
    assert_eq!(models[0].id, "fetch-a");
    let second = remote::fetch(&base, &OPENAI, etag.as_deref(), CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(second, Fetched::NotModified));
    let requests = task.await.unwrap();
    assert!(
        requests[0].starts_with("GET /api/models/providers/openai "),
        "{}",
        requests[0]
    );
    assert!(!requests[0].to_ascii_lowercase().contains("if-none-match"));
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("if-none-match: w/\"v1\"")
    );
    for request in &requests {
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("user-agent: spore/"), "{request}");
        assert!(
            !lower.contains("authorization") && !lower.contains("x-api-key"),
            "{request}"
        );
    }
}

#[tokio::test]
async fn a_not_modified_answer_without_a_sent_etag_is_a_failure() {
    let (base, _task) = server(vec![(304, vec![], String::new())]).await;
    assert!(
        remote::fetch(&base, &OPENAI, None, CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rejected_oversized_and_empty_answers_are_errors() {
    let big = "x".repeat(remote::MAX_BODY_BYTES + 1);
    let (base, _task) = server(vec![
        (500, vec![], "{}".into()),
        (200, vec![], big),
        (200, vec![], "[]".into()),
        (200, vec![], "not json".into()),
    ])
    .await;
    for _ in 0..4 {
        assert!(
            remote::fetch(&base, &OPENAI, None, CancellationToken::new())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn an_unusable_etag_is_not_echoed_or_stored() {
    let body = json!([entry("openai", "etag-a", "openai-responses")]).to_string();
    let (base, task) = server(vec![(200, vec![("ETag", "a".repeat(300))], body)]).await;
    let Fetched::Updated { etag, .. } = remote::fetch(
        &base,
        &OPENAI,
        Some("bad\u{1}tag"),
        CancellationToken::new(),
    )
    .await
    .unwrap() else {
        panic!("list expected");
    };
    assert!(etag.is_none());
    let requests = task.await.unwrap();
    assert!(!requests[0].to_ascii_lowercase().contains("if-none-match"));
}

#[tokio::test]
async fn a_cancelled_fetch_stops_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api", listener.local_addr().unwrap());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(remote::fetch(&base, &OPENAI, None, cancel).await.is_err());
}

#[tokio::test]
async fn plain_http_to_a_remote_host_is_refused() {
    assert!(
        remote::fetch(
            "http://example.com/api",
            &OPENAI,
            None,
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert!(
        remote::fetch(
            "https://user:pw@example.com/api",
            &OPENAI,
            None,
            CancellationToken::new()
        )
        .await
        .is_err()
    );
}
