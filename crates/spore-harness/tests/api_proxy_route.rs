//! The proxy must send the configured route's model, not the session's.

use spore_harness::{application::api_proxy_provider, config::Config};

fn config() -> Config {
    Config {
        state_dir: std::env::temp_dir(),
        provider: Some(spore_models::http::Kind::OpenAi),
        model: Some("session-model".into()),
        provider_rotation: false,
        default_models: None,
        ..Default::default()
    }
}

#[test]
fn a_pinned_route_wins_over_the_session_model() {
    let provider = api_proxy_provider(&config(), "opencode-go/deepseek-v4.1-flash").unwrap();
    assert_eq!(provider.model().id, "deepseek-v4.1-flash");
}

#[test]
fn current_follows_the_session_route() {
    let provider = api_proxy_provider(&config(), "current").unwrap();
    assert_eq!(provider.model().id, "session-model");
}

#[test]
fn switching_route_switches_the_model_every_time() {
    let config = config();
    for route in [
        "opencode-go/deepseek-v4.1-flash",
        "codex/gpt-6.1-sol",
        "opencode/kimi-k3",
    ] {
        let provider = api_proxy_provider(&config, route).unwrap();
        let model = route.split_once('/').unwrap().1;
        assert_eq!(provider.model().id, model, "{route}");
    }
}
