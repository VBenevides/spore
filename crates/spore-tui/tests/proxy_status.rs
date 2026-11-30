//! `/api-proxy status` overlay: saved/running values, endpoint families, and a
//! copy-pastable health check.

use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_tui::{ClientState, Editor};

const KEY_FILE: &str = "/home/user/.spore/auth/api-proxy.key";

fn configuration(provider_model: &str, compatibility: &str) -> Value {
    json!({
        "port": 9001,
        "provider_model": provider_model,
        "compatibility": compatibility,
        "max_body_bytes": 16 * 1024 * 1024,
    })
}

fn status(enabled: bool, provider_model: &str, compatibility: &str) -> Value {
    let saved = configuration(provider_model, compatibility);
    json!({
        "enabled": enabled,
        "host": "127.0.0.1",
        "port": 9001,
        "configuration": saved.clone(),
        "active_configuration": if enabled { saved } else { Value::Null },
        "key_file": KEY_FILE,
    })
}

fn render(width: u16, height: u16, status: Value, provider: Option<&str>, scroll: u16) -> String {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = match provider {
        Some(provider) => json!({"provider": provider}),
        None => json!({}),
    };
    state.proxy_status = Some(status);
    state.proxy_scroll = scroll;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &Editor::default(), 0))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_contains(content: &str, expected: &[&str]) {
    for text in expected {
        assert!(
            content.contains(text),
            "missing {text:?} from the rendered panel:\n{content}"
        );
    }
}

#[test]
fn stopped_proxy_lists_saved_configuration_and_health_check() {
    let content = render(110, 32, status(false, "current", "auto"), None, 0);
    assert_contains(
        &content,
        &[
            "API proxy status",
            "stopped",
            "127.0.0.1:9001",
            "auto",
            "16 MiB",
            "/api-proxy enable",
            KEY_FILE,
            "Start with /api-proxy enable first.",
            "c copy test commands",
        ],
    );
    assert!(content.contains("GET /v1/models"), "{content}");
    assert!(
        !content.contains("running"),
        "stopped status must not claim the listener runs:\n{content}"
    );
}

#[test]
fn running_openai_compatibility_lists_openai_endpoints_and_curl() {
    let content = render(110, 32, status(true, "openai/gpt-4.1", "openai"), None, 0);
    assert_contains(
        &content,
        &[
            "running",
            "/v1/chat/completions",
            "/v1/responses",
            "/v1/models",
            "curl -sS -H \"Authorization: Bearer $KEY\" http://127.0.0.1:9001/v1/models",
        ],
    );
    assert!(
        !content.contains("/v1/messages"),
        "OpenAI compatibility must not advertise Anthropic endpoints:\n{content}"
    );
}

#[test]
fn anthropic_and_both_compatibility_list_messages_endpoints() {
    for compatibility in ["anthropic", "both"] {
        let content = render(
            110,
            32,
            status(true, "anthropic/claude-sonnet-4", compatibility),
            None,
            0,
        );
        assert_contains(
            &content,
            &["/v1/models", "/v1/messages", "/v1/messages/count_tokens"],
        );
    }
    let both = render(110, 32, status(true, "current", "both"), None, 0);
    assert_contains(
        &both,
        &[
            "/v1/chat/completions",
            "/v1/responses",
            "/v1/messages",
            "/v1/messages/count_tokens",
        ],
    );
}

#[test]
fn automatic_compatibility_follows_the_session_provider() {
    let content = render(
        110,
        32,
        status(true, "current", "auto"),
        Some("anthropic"),
        0,
    );
    assert_contains(
        &content,
        &[
            "current (session: anthropic)",
            "/v1/messages",
            "/v1/messages/count_tokens",
        ],
    );
    assert!(
        !content.contains("/v1/chat/completions"),
        "auto on an Anthropic session must not advertise OpenAI endpoints:\n{content}"
    );
}

#[test]
fn automatic_compatibility_without_a_provider_shows_both_families() {
    let content = render(110, 32, status(true, "current", "auto"), None, 0);
    assert_contains(
        &content,
        &[
            "/v1/chat/completions",
            "/v1/responses",
            "/v1/messages",
            "/v1/messages/count_tokens",
            "session route decides",
        ],
    );
}

#[test]
fn very_narrow_terminal_does_not_panic_and_shows_the_close_hint() {
    let content = render(18, 8, status(true, "openai/gpt-4.1", "openai"), None, 0);
    assert!(
        content.contains("Resize") && content.contains("Esc"),
        "narrow panel should ask for a resize and show how to close:\n{content}"
    );
}
