//! `auto` follows the route's provider family; the explicit settings pin one
//! family or open both. Endpoints outside the served family 404 before any
//! provider is resolved.

use spore_protocol::api_proxy::{Compatibility, Family, family_of, route_family};
use spore_server::api_proxy::adapters;
use std::sync::Arc;

fn config(compatibility: Compatibility) -> spore_protocol::api_proxy::Config {
    spore_protocol::api_proxy::Config {
        compatibility,
        ..Default::default()
    }
}

fn unresolvable() -> adapters::Resolver {
    Arc::new(|| panic!("an unserved endpoint resolved a provider"))
}

async fn status(compatibility: Compatibility, family: Family, path: &str) -> u16 {
    let handler = adapters::handler_with_family(
        config(compatibility),
        unresolvable(),
        Arc::new(move || family),
    );
    adapters::call(&handler, path, serde_json::json!({}))
        .await
        .status()
        .as_u16()
}

#[tokio::test]
async fn auto_serves_only_the_route_family() {
    for path in ["/v1/chat/completions", "/v1/responses"] {
        assert_eq!(
            status(Compatibility::Auto, Family::Openai, path).await,
            400,
            "{path}"
        );
        assert_eq!(
            status(Compatibility::Auto, Family::Anthropic, path).await,
            404,
            "{path}"
        );
    }
    assert_eq!(
        status(Compatibility::Auto, Family::Anthropic, "/v1/messages").await,
        400
    );
    assert_eq!(
        status(Compatibility::Auto, Family::Openai, "/v1/messages").await,
        404
    );
    assert_eq!(
        status(
            Compatibility::Auto,
            Family::Anthropic,
            "/v1/messages/count_tokens"
        )
        .await,
        400
    );
}

#[tokio::test]
async fn explicit_settings_pin_or_open_the_families() {
    assert_eq!(
        status(Compatibility::Anthropic, Family::Openai, "/v1/messages").await,
        400,
        "an explicit setting wins over the route family"
    );
    assert_eq!(
        status(Compatibility::Anthropic, Family::Openai, "/v1/responses").await,
        404
    );
    assert_eq!(
        status(Compatibility::Openai, Family::Anthropic, "/v1/responses").await,
        400
    );
    assert_eq!(
        status(Compatibility::Openai, Family::Anthropic, "/v1/messages").await,
        404
    );
    assert_eq!(
        status(Compatibility::Both, Family::Openai, "/v1/messages").await,
        400
    );
}

#[test]
fn families_follow_the_provider_defaults() {
    assert_eq!(family_of("codex"), Family::Openai);
    assert_eq!(family_of("openai"), Family::Openai);
    assert_eq!(family_of("claude"), Family::Anthropic);
    assert_eq!(family_of("anthropic"), Family::Anthropic);
    assert_eq!(family_of("opencode"), Family::Openai);
    assert_eq!(route_family("claude/claude-sonnet-4-5"), Family::Anthropic);
    assert_eq!(route_family("codex/gpt-5.4"), Family::Openai);
    assert_eq!(
        route_family("current"),
        Family::Openai,
        "current is resolved per request by the listener"
    );
}

#[test]
fn compatibility_choices_round_trip() {
    for compatibility in [
        Compatibility::Auto,
        Compatibility::Openai,
        Compatibility::Anthropic,
        Compatibility::Both,
    ] {
        assert_eq!(
            Compatibility::parse(compatibility.as_str()),
            Some(compatibility)
        );
    }
    assert_eq!(Compatibility::parse("grpc"), None);
    assert_eq!(Compatibility::default(), Compatibility::Auto);
    assert_eq!(Compatibility::Auto.serves(Family::Anthropic), [false, true]);
    assert_eq!(Compatibility::Both.serves(Family::Openai), [true, true]);
}

#[test]
fn legacy_endpoint_switches_fold_into_compatibility() {
    let migrated = |json: serde_json::Value| -> Compatibility {
        serde_json::from_value::<spore_protocol::api_proxy::Config>(json)
            .unwrap()
            .compatibility
    };
    assert_eq!(
        migrated(
            serde_json::json!({"chat_completions": true, "responses": true, "messages": true})
        ),
        Compatibility::Both
    );
    assert_eq!(
        migrated(
            serde_json::json!({"chat_completions": true, "responses": false, "messages": false})
        ),
        Compatibility::Openai
    );
    assert_eq!(
        migrated(
            serde_json::json!({"chat_completions": false, "responses": false, "messages": true})
        ),
        Compatibility::Anthropic
    );
    assert_eq!(
        migrated(
            serde_json::json!({"chat_completions": false, "responses": false, "messages": false})
        ),
        Compatibility::Auto
    );
    assert_eq!(
        migrated(serde_json::json!({})),
        Compatibility::Auto,
        "fresh configuration defaults to auto"
    );
    assert_eq!(
        migrated(serde_json::json!({"compatibility": "anthropic", "messages": true})),
        Compatibility::Anthropic,
        "the new field wins over legacy switches"
    );
    let saved = serde_json::to_value(config(Compatibility::Anthropic)).unwrap();
    assert!(
        saved.get("messages").is_none(),
        "legacy keys are not rewritten"
    );
    assert_eq!(
        serde_json::from_value::<spore_protocol::api_proxy::Config>(saved)
            .unwrap()
            .compatibility,
        Compatibility::Anthropic
    );
    assert!(
        serde_json::from_value::<spore_protocol::api_proxy::Config>(
            serde_json::json!({"streaming": true})
        )
        .is_err(),
        "unknown keys still fail"
    );
}
