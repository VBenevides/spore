use super::*;
use crate::Message;

fn fixture_request(max_output_tokens: usize) -> Request {
    Request {
        system: "fixture".into(),
        messages: vec![Message::user("hello")].into(),
        tools: vec![],
        max_output_tokens,
    }
}

fn provider(kind: Kind, model: &str) -> HttpProvider {
    HttpProvider::new(
        kind,
        model,
        Secret::new(String::new()),
        None,
        Some("fixture-account".into()),
    )
    .unwrap()
}

#[test]
fn compatible_endpoint_requires_a_url_and_uses_chat_completions() {
    assert!(
        HttpProvider::new(
            Kind::OpenAiCompatible,
            "local-model",
            Secret::new(String::new()),
            None,
            None
        )
        .is_err()
    );
    for base in [
        "http://127.0.0.1:8080",
        "http://127.0.0.1:8080/v1/",
        "http://127.0.0.1:8080/v1/chat/completions",
    ] {
        let provider = HttpProvider::new(
            Kind::OpenAiCompatible,
            "local-model",
            Secret::new(String::new()),
            Some(base),
            None,
        )
        .unwrap();
        assert_eq!(provider.endpoint.path(), "/v1/chat/completions");
        assert_eq!(
            provider.payload(&fixture_request(64)).unwrap()["model"],
            "local-model"
        );
    }
    assert!(
        HttpProvider::new(
            Kind::OpenAiCompatible,
            "model",
            Secret::new(String::new()),
            Some("http://example.com/v1"),
            None
        )
        .is_err()
    );
}

#[test]
fn compatible_endpoint_uses_optional_bearer_auth() {
    for (key, expected) in [("", None), ("test-key", Some("Bearer test-key"))] {
        let provider = HttpProvider::new(
            Kind::OpenAiCompatible,
            "model",
            Secret::new(key),
            Some("http://127.0.0.1:8080/v1"),
            None,
        )
        .unwrap();
        let outgoing = provider.client.post(provider.endpoint.clone());
        let request = provider
            .authorize(outgoing, &fixture_request(64))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap()),
            expected
        );
    }
}

#[test]
fn anthropic_and_claude_cache_the_system_and_latest_content() {
    for kind in [Kind::Anthropic, Kind::Claude] {
        let mut request = fixture_request(64);
        request.messages.push(Message::user("next"));
        let body = provider(kind, "claude-sonnet-4-6")
            .payload(&request)
            .unwrap();
        let system = body["system"].as_array().unwrap();
        assert_eq!(
            system.last().unwrap()["cache_control"],
            json!({"type":"ephemeral"})
        );
        assert!(
            system[..system.len() - 1]
                .iter()
                .all(|block| block.get("cache_control").is_none())
        );
        assert_eq!(
            body["messages"][1]["content"][0]["cache_control"],
            json!({"type":"ephemeral"})
        );
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["stream"], true);
        request.messages.push(Message::user(""));
        let empty = provider(kind, "claude-sonnet-4-6")
            .payload(&request)
            .unwrap();
        assert_eq!(empty["messages"][2]["content"], json!([]));
        assert!(
            empty["messages"][1]["content"][0]
                .get("cache_control")
                .is_none()
        );
    }
}

#[test]
fn anthropic_cache_counters_remain_separate_from_fresh_input() {
    for kind in [Kind::Anthropic, Kind::Claude] {
        let mut state = Accumulator::default();
        state
            .accept(
                kind,
                &json!({"type":"message_start", "message":{"usage":{
                    "input_tokens":10, "output_tokens":0,
                    "cache_creation_input_tokens":30, "cache_read_input_tokens":60
                }}}),
                &fixture_request(64),
            )
            .unwrap();
        state.accept(kind, &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}), &fixture_request(64)).unwrap();
        assert_eq!(state.reply.usage.input_tokens, 10);
        assert_eq!(state.reply.usage.cache_write_tokens, 30);
        assert_eq!(state.reply.usage.cache_read_tokens, 60);
        assert_eq!(state.reply.usage.prompt_tokens(), 100);
        assert_eq!(state.reply.usage.output_tokens, 5);
    }
}

#[test]
fn responses_reasoning_uses_catalog_wire_values() {
    use crate::ReasoningEffort::{High, Low, Max, Medium, Minimal, None as NoEffort, XHigh};
    let levels = [NoEffort, Minimal, Low, Medium, High, XHigh, Max];
    provider(Kind::Codex, "gpt-6-luna")
        .with_reasoning(None)
        .unwrap();
    assert_eq!(
        provider(Kind::Codex, "gpt-6-luna").reasoning_levels(),
        &levels
    );
    for (effort, wire) in [
        (NoEffort, "none"),
        (Minimal, "low"),
        (Low, "low"),
        (Medium, "medium"),
        (High, "high"),
        (XHigh, "xhigh"),
        (Max, "max"),
    ] {
        let body = provider(Kind::Codex, "gpt-6-luna")
            .with_reasoning(Some(effort))
            .unwrap()
            .payload(&fixture_request(64))
            .unwrap();
        assert_eq!(body["reasoning"], json!({"effort":wire}));
    }
}

#[test]
fn unsupported_reasoning_levels_are_rejected_without_clamping() {
    use crate::ReasoningEffort::{High, Low, Medium, None as NoEffort};
    let plan_provider = provider(Kind::OpenAi, "gpt-5-pro");
    assert_eq!(plan_provider.reasoning_levels(), &[High]);
    let error = plan_provider
        .with_reasoning(Some(Medium))
        .err()
        .expect("medium must be rejected");
    assert_eq!(
        error.to_string(),
        "invalid model request: reasoning effort medium is unsupported for this model; supported: high"
    );
    let body = provider(Kind::OpenAi, "gpt-5-pro")
        .with_reasoning(Some(High))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["reasoning"], json!({"effort":"high"}));

    let unsupported = provider(Kind::OpenAi, "gpt-4.1");
    assert!(unsupported.reasoning_levels().is_empty());
    let error = unsupported
        .with_reasoning(Some(Low))
        .err()
        .expect("a non-reasoning model must reject low");
    assert_eq!(
        error.to_string(),
        "invalid model request: reasoning effort low is unsupported for this model; supported: "
    );
    assert!(
        provider(Kind::OpenAi, "gpt-4.1")
            .with_reasoning(None)
            .is_ok()
    );
    assert!(
        provider(Kind::OpenAi, "gpt-4.1")
            .with_reasoning(Some(NoEffort))
            .is_err()
    );
}

#[test]
fn provider_limits_match_the_bundled_catalog() {
    let large = provider(Kind::Anthropic, "claude-haiku-5-5").model();
    assert_eq!(large.output_tokens, 128_000);

    let codex = provider(Kind::Codex, "gpt-5.6-luna").model();
    assert_eq!(codex.context_tokens, 272_000);
    assert_eq!(codex.output_tokens, 128_000);

    let claude = provider(Kind::Claude, "claude-sonnet-4-5").model();
    assert_eq!(claude.context_tokens, 200_000);
    assert_eq!(claude.output_tokens, 64_000);

    let unknown = provider(Kind::OpenCodeGo, "unknown-model").model();
    assert_eq!(unknown.context_tokens, 128_000);
    assert_eq!(unknown.output_tokens, 4096);
}

#[test]
fn anthropic_adaptive_reasoning_uses_output_config_without_a_budget() {
    use crate::ReasoningEffort::Medium;
    let provider = provider(Kind::Anthropic, "claude-opus-4-6");
    assert!(provider.reasoning_levels().contains(&Medium));
    let body = provider
        .with_reasoning(Some(Medium))
        .unwrap()
        .payload(&fixture_request(100))
        .unwrap();
    assert_eq!(
        body["thinking"],
        json!({"type":"adaptive","display":"summarized"})
    );
    assert_eq!(body["output_config"], json!({"effort":"medium"}));
    assert!(body["thinking"].get("budget_tokens").is_none());
    assert_eq!(body["max_tokens"], json!(100));
}

#[test]
fn anthropic_budget_reasoning_adjusts_budget_and_max_tokens() {
    use crate::ReasoningEffort::{High, Low, Medium, Minimal};
    let model = crate::catalog::find(Kind::Anthropic, "claude-haiku-4-5").unwrap();
    assert!(!model.force_adaptive_thinking);
    for (effort, budget, max_tokens) in [
        (Minimal, 1024, 1124),
        (Low, 2048, 2148),
        (Medium, 8192, 8292),
        (High, 16384, 16484),
    ] {
        let body = provider(Kind::Anthropic, "claude-haiku-4-5")
            .with_reasoning(Some(effort))
            .unwrap()
            .payload(&fixture_request(100))
            .unwrap();
        assert_eq!(
            body["thinking"],
            json!({"type":"enabled","budget_tokens":budget,"display":"summarized"})
        );
        assert_eq!(body["max_tokens"], json!(max_tokens));
    }
    let body = provider(Kind::Anthropic, "claude-haiku-4-5")
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(100))
        .unwrap();
    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], json!(100));
}

#[test]
fn discovered_deepseek_plan_controls_thinking_and_rejects_unsupported_levels() {
    use crate::ReasoningEffort::{High, Low, Max, Medium};
    let plan = ReasoningPlan::from_discovery(
        "deepseek-v4.1-flash",
        &["low".into(), "high".into(), "max".into()],
    )
    .unwrap();
    let deepseek =
        provider(Kind::OpenCodeGo, "deepseek-v4.1-flash").with_reasoning_plan(Some(plan.clone()));
    assert_eq!(deepseek.reasoning_levels(), &[Low, High, Max]);
    let body = deepseek.payload(&fixture_request(64)).unwrap();
    assert!(body.get("thinking").is_none());
    assert!(body.get("reasoning_effort").is_none());
    assert!(
        provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
            .with_reasoning_plan(Some(plan.clone()))
            .with_reasoning(Some(crate::ReasoningEffort::None))
            .is_err()
    );

    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(plan.clone()))
        .with_reasoning(Some(Low))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["thinking"], json!({"type":"enabled"}));
    assert_eq!(body["reasoning_effort"], json!("low"));

    let error = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(plan))
        .with_reasoning(Some(Medium))
        .err()
        .expect("medium is not advertised for this plan");
    assert_eq!(
        error.to_string(),
        "invalid model request: reasoning effort medium is unsupported for this model; supported: low, high, max"
    );

    let reviewed = ReasoningPlan::from_discovery(
        "deepseek-v4.1-flash",
        &["low".into(), "medium".into(), "high".into(), "max".into()],
    )
    .unwrap();
    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(reviewed))
        .with_reasoning(Some(Medium))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["thinking"], json!({"type":"enabled"}));
    assert_eq!(body["reasoning_effort"], json!("medium"));
}

#[test]
fn summary_requests_disable_reasoning_whatever_the_selected_level() {
    use crate::ReasoningEffort::{High, Max};
    let plan = ReasoningPlan::from_discovery(
        "deepseek-v4.1-flash",
        &["low".into(), "high".into(), "max".into()],
    )
    .unwrap();
    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(plan))
        .with_reasoning(Some(Max))
        .unwrap()
        .without_reasoning()
        .payload(&fixture_request(16_384))
        .unwrap();
    assert_eq!(body["thinking"], json!({"type":"disabled"}));
    assert!(body.get("reasoning_effort").is_none());

    let plan =
        ReasoningPlan::from_discovery("fixture-chat", &["low".into(), "high".into()]).unwrap();
    let body = provider(Kind::OpenCode, "fixture-chat")
        .with_reasoning_plan(Some(plan))
        .with_reasoning(Some(High))
        .unwrap()
        .without_reasoning()
        .payload(&fixture_request(16_384))
        .unwrap();
    assert_eq!(body["reasoning_effort"], json!("none"));
    assert!(body.get("thinking").is_none());
}

#[test]
fn discovered_chat_plan_emits_top_level_reasoning_effort() {
    use crate::ReasoningEffort::High;
    let plan =
        ReasoningPlan::from_discovery("fixture-chat", &["low".into(), "high".into()]).unwrap();
    let chat = provider(Kind::OpenCode, "fixture-chat").with_reasoning_plan(Some(plan.clone()));
    let body = chat
        .with_reasoning(Some(High))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["reasoning_effort"], json!("high"));
    assert!(body.get("thinking").is_none());

    let body = provider(Kind::OpenCode, "fixture-chat")
        .with_reasoning_plan(Some(plan))
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn off_mappings_send_explicit_values_and_omit_null_or_missing_ones() {
    use crate::ReasoningEffort::None as NoEffort;
    let body = provider(Kind::OpenAi, "gpt-6-luna")
        .with_reasoning(Some(NoEffort))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["reasoning"], json!({"effort":"none"}));
    let body = provider(Kind::OpenAi, "gpt-6-luna")
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning").is_none());
    for model in ["gpt-6-astra", "gpt-6.1-sol"] {
        let body = provider(Kind::OpenAi, model)
            .with_reasoning(None)
            .unwrap()
            .payload(&fixture_request(64))
            .unwrap();
        assert!(body.get("reasoning").is_none());
    }
    let body = provider(Kind::Codex, "gpt-5.6-luna")
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning").is_none());
    let body = provider(Kind::Codex, "gpt-5.6-luna")
        .with_reasoning(Some(NoEffort))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["reasoning"], json!({"effort":"none"}));
    assert!(
        provider(Kind::Codex, "gpt-6.1-sol")
            .with_reasoning(Some(NoEffort))
            .is_err()
    );

    let chat = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6-luna",
        Secret::new(String::new()),
        Some("https://example.com/v1/chat/completions"),
        None,
    )
    .unwrap();
    let body = chat
        .with_reasoning(Some(NoEffort))
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert_eq!(body["reasoning_effort"], json!("none"));
    assert!(body.get("thinking").is_none());
    let chat = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6-luna",
        Secret::new(String::new()),
        Some("https://example.com/v1/chat/completions"),
        None,
    )
    .unwrap();
    let body = chat
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning_effort").is_none());
    let body = provider(Kind::OpenAi, "gpt-6-luna")
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning").is_none());
    let chat = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6-astra",
        Secret::new(String::new()),
        Some("https://example.com/v1/chat/completions"),
        None,
    )
    .unwrap();
    let body = chat
        .with_reasoning(None)
        .unwrap()
        .payload(&fixture_request(64))
        .unwrap();
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn reasoning_effort_names_roundtrip_exactly_and_reject_unknown_values() {
    use crate::ReasoningEffort;
    for (effort, name) in [
        (ReasoningEffort::None, "none"),
        (ReasoningEffort::Minimal, "minimal"),
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "medium"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "xhigh"),
        (ReasoningEffort::Max, "max"),
    ] {
        assert_eq!(
            serde_json::to_string(&effort).unwrap(),
            format!("\"{name}\"")
        );
        assert_eq!(
            serde_json::from_str::<ReasoningEffort>(&format!("\"{name}\"")).unwrap(),
            effort
        );
    }
    for invalid in ["\"unlimited\"", "\"x_high\"", "\"none\"extra"] {
        assert!(serde_json::from_str::<ReasoningEffort>(invalid).is_err());
    }
}

#[test]
fn go_session_is_stable_for_the_same_first_two_messages() {
    let provider = HttpProvider::new(
        Kind::OpenCodeGo,
        "kimi-k3",
        Secret::new(String::new()),
        None,
        None,
    )
    .unwrap();
    let request = |first: &str, second: &str, third: &str| Request {
        system: "fixture".into(),
        messages: vec![
            Message::user(first),
            Message::user(second),
            Message::user(third),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 64,
    };
    let first = provider.session_id(&request("one", "two", "three"));
    assert!(first.starts_with("spore-"));
    assert_eq!(
        first,
        provider.session_id(&request("one", "two", "different"))
    );
    assert_ne!(
        first,
        provider.session_id(&request("one", "changed", "three"))
    );
    let other_model = HttpProvider::new(
        Kind::OpenCodeGo,
        "other-model",
        Secret::new(String::new()),
        None,
        None,
    )
    .unwrap();
    assert_ne!(
        first,
        other_model.session_id(&request("one", "two", "three"))
    );
}

#[test]
fn codex_requests_carry_a_stable_session_header() {
    let provider = HttpProvider::new(
        Kind::Codex,
        "gpt-6-luna",
        Secret::new(String::new()),
        Some("http://127.0.0.1:9"),
        Some("account-1".into()),
    )
    .unwrap();
    let request = Request {
        system: "fixture".into(),
        messages: vec![Message::user("one"), Message::user("two")].into(),
        tools: vec![],
        max_output_tokens: 64,
    };
    let headers = provider.codex_headers("account-1", &request);
    let header = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| *header == name)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(header("chatgpt-account-id").as_deref(), Some("account-1"));
    assert_eq!(header("originator").as_deref(), Some("pi"));
    assert_eq!(header("session_id"), Some(provider.session_id(&request)));
    assert!(provider.session_id(&request).starts_with("spore-"));
}

#[test]
fn gpt_cache_routing_survives_checkpoints_and_http_reconstruction() {
    for kind in [Kind::Codex, Kind::OpenAi] {
        let routing = std::sync::Arc::default();
        let provider = || {
            HttpProvider::new(
                kind,
                "gpt-6-luna",
                Secret::new(String::new()),
                Some("http://127.0.0.1:9"),
                Some("account-1".into()),
            )
            .unwrap()
            .with_cache_routing(std::sync::Arc::clone(&routing))
        };
        let first = Request {
            system: "fixture".into(),
            messages: vec![
                Message::user("original prompt"),
                Message::assistant_text("answer"),
            ]
            .into(),
            tools: vec![],
            max_output_tokens: 64,
        };
        let initial = provider();
        let body = initial.responses_payload(&first).unwrap();
        let key = body["prompt_cache_key"].as_str().unwrap();
        assert!(!key.is_empty());
        let mut compacted = first.clone();
        compacted.messages = vec![
            Message::assistant_text("checkpoint summary"),
            Message::user("next"),
        ]
        .into();
        assert_ne!(initial.session_id(&first), initial.session_id(&compacted));
        assert_eq!(
            initial.responses_payload(&compacted).unwrap()["prompt_cache_key"],
            key
        );
        // OAuth builds a fresh HTTP provider on every request, including refreshes.
        let rebuilt = provider();
        assert_eq!(
            rebuilt.responses_payload(&compacted).unwrap()["prompt_cache_key"],
            key
        );
        if kind == Kind::Codex {
            assert_eq!(rebuilt.codex_headers("account-1", &compacted)[3].1, key);
        } else {
            assert_eq!(initial.chat_payload(&first)["prompt_cache_key"], key);
            assert_eq!(rebuilt.chat_payload(&compacted)["prompt_cache_key"], key);
        }
    }
}

#[test]
fn opencode_payload_uses_max_tokens_and_omits_empty_tools() {
    for kind in [Kind::OpenCode, Kind::OpenCodeGo] {
        let provider =
            HttpProvider::new(kind, "kimi-k3", Secret::new(String::new()), None, None).unwrap();
        let body = provider
            .payload(&Request {
                system: "fixture".into(),
                messages: vec![Message::user("hello")].into(),
                tools: vec![],
                max_output_tokens: 64,
            })
            .unwrap();
        assert_eq!(body["max_tokens"], json!(64));
        assert!(body.get("max_completion_tokens").is_none());
        assert!(body.get("tools").is_none());
        assert!(body.get("stream_options").is_none());
    }
    let openai = HttpProvider::new(
        Kind::OpenAi,
        "gpt-5",
        Secret::new(String::new()),
        Some("https://example.com/v1/chat/completions"),
        None,
    )
    .unwrap();
    let body = openai
        .payload(&Request {
            system: "fixture".into(),
            messages: vec![Message::user("hello")].into(),
            tools: vec![],
            max_output_tokens: 64,
        })
        .unwrap();
    assert_eq!(body["max_completion_tokens"], json!(64));
    assert!(body["tools"].is_array());
}

#[test]
fn oversized_complete_event_is_rejected_even_in_one_chunk() {
    let mut decoder = Decoder::default();
    let bytes = format!("data: {}\n\n", "x".repeat(1_048_577));
    assert!(decoder.push(bytes.as_bytes()).is_err());
}
#[test]
fn codex_terminal_text_is_authoritative() {
    let mut state = Accumulator::default();
    state.reply.text = "partial".into();
    state.accept(Kind::Codex,&json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"complete answer"}]}],"usage":{}}}), &fixture_request(64)).unwrap();
    assert_eq!(state.reply.text, "complete answer");
    assert!(!state.reply.truncated);
}

#[test]
fn chat_and_anthropic_output_limits_are_typed_truncation() {
    let mut chat = Accumulator::default();
    chat.accept(
        Kind::OpenAi,
        &json!({"choices":[{"delta":{},"finish_reason":"length"}]}),
        &fixture_request(64),
    )
    .unwrap();
    assert!(chat.finished);
    assert!(chat.reply.truncated);
    assert_eq!(chat.reply.stop_reason, "length");

    let mut anthropic = Accumulator::default();
    anthropic
        .accept(
            Kind::Anthropic,
            &json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}),
            &fixture_request(64),
        )
        .unwrap();
    assert!(anthropic.reply.truncated);
    assert_eq!(anthropic.reply.stop_reason, "max_tokens");
    anthropic
        .accept(
            Kind::Anthropic,
            &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
            &fixture_request(64),
        )
        .unwrap();
    assert!(!anthropic.reply.truncated);
    assert_eq!(anthropic.reply.usage.output_tokens, 4);
}

#[test]
fn responses_output_limit_is_truncated_and_other_incomplete_reasons_fail() {
    let mut state = Accumulator::default();
    state
        .accept(
            Kind::Codex,
            &json!({"type":"response.incomplete","response":{
                "status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"},
                "output":[{"type":"message","content":[{"type":"output_text","text":"partial"}]}],
                "usage":{"input_tokens":5,"output_tokens":2}
            }}),
            &fixture_request(64),
        )
        .unwrap();
    assert!(state.finished);
    assert!(state.reply.truncated);
    assert_eq!(state.reply.text, "partial");
    assert_eq!(state.reply.stop_reason, "max_output_tokens");
    assert_eq!(state.reply.usage.input_tokens, 5);
    assert_eq!(state.reply.usage.output_tokens, 2);

    let mut filtered = Accumulator::default();
    let error = filtered
        .accept(
            Kind::Codex,
            &json!({"type":"response.incomplete","response":{
                "status":"incomplete",
                "incomplete_details":{"reason":"content_filter"},
                "output":[]
            }}),
            &fixture_request(64),
        )
        .unwrap_err()
        .to_string();
    assert!(!filtered.reply.truncated);
    assert!(!error.contains("content_filter"));
}

#[test]
fn provider_error_payloads_are_not_echoed() {
    let mut state = Accumulator::default();
    let error = state
        .accept(
            Kind::Codex,
            &json!({"type":"response.failed","response":{"error":{"message":"secret provider body"}}}),
            &fixture_request(64),
        )
        .unwrap_err()
        .to_string();
    assert!(!error.contains("secret provider body"));
}

#[test]
fn context_limit_codes_and_messages_are_detected_without_echoing_text() {
    for body in [
        json!({"error":{"code":"context_length_exceeded","message":"secret provider body"}}),
        json!({"error":{"type":"context_window_exceeded"}}),
        json!({"error":{"message":"This model's maximum context length is 8192 tokens"}}),
        json!({"detail":"prompt is too long: secret provider body"}),
        json!({"message":"input is too long; reduce the length of the messages"}),
    ] {
        assert!(errors::context_limit(&body), "{body}");
    }
    for body in [
        json!({"error":{"code":"invalid_function_parameters","message":"bad schema"}}),
        json!({"error":{"code":"model_not_found","message":"missing model"}}),
        json!({"detail":"request rejected"}),
    ] {
        assert!(!errors::context_limit(&body), "{body}");
    }
}

#[test]
fn streamed_context_limit_events_are_typed_and_private() {
    let mut state = Accumulator::default();
    let error = state
        .accept(
            Kind::Anthropic,
            &json!({"type":"error","error":{
                "type":"invalid_request_error",
                "message":"prompt is too long: secret provider body"
            }}),
            &fixture_request(64),
        )
        .unwrap_err();
    assert!(matches!(error, ModelError::ContextLimit));
    assert!(!error.to_string().contains("secret provider body"));
}

#[test]
fn context_limit_survives_a_retry_wrapper() {
    let wrapped = ModelError::RetryExhausted {
        attempts: 2,
        source: Box::new(ModelError::ContextLimit),
    };
    assert!(wrapped.is_context_limit());
    assert!(!ModelError::Provider("generic".into()).is_context_limit());
}

#[test]
fn chat_emits_a_complete_tool_call_when_finish_reason_arrives() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    let first = state
        .accept(
            Kind::OpenAi,
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"search","arguments":"{\"path\":\".\","}}]}}]}),
            &request,
        )
        .unwrap();
    assert!(first.tools.is_empty());
    let second = state
        .accept(
            Kind::OpenAi,
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"query\":\"needle\"}"}}]},"finish_reason":"tool_calls"}]}),
            &request,
        )
        .unwrap();
    assert_eq!(
        second.tools,
        vec![ToolCall {
            id: "call-1".into(),
            name: "search".into(),
            arguments: json!({"path":".","query":"needle"}),
        }]
    );
    assert_eq!(state.tools.len(), 1);
}

#[test]
fn chat_truncated_tool_calls_report_an_actionable_error_without_raw_json() {
    for reason in ["length", "max_tokens"] {
        let mut state = Accumulator::default();
        state
            .accept(
                Kind::OpenAi,
                &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"write","arguments":"{\"path\":\"notes.txt\",\"content\":\"partial"}}]}}]}),
                &fixture_request(64),
            )
            .unwrap();
        let error = state
            .accept(
                Kind::OpenAi,
                &json!({"choices":[{"delta":{},"finish_reason":reason}]}),
                &fixture_request(64),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("model output was truncated while generating a tool call"));
        assert!(!error.contains("notes.txt"));
        assert!(!error.contains("partial"));
    }
}

#[test]
fn chat_non_truncated_tool_calls_keep_the_malformed_arguments_error() {
    let mut state = Accumulator::default();
    state
        .accept(
            Kind::OpenAi,
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"write","arguments":"{\"path\":"}}]}}]}),
            &fixture_request(64),
        )
        .unwrap();
    let error = state
        .accept(
            Kind::OpenAi,
            &json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            &fixture_request(64),
        )
        .unwrap_err();
    assert!(matches!(error, ModelError::IncompleteToolCall(Some(_))));
    assert_eq!(
        error.diagnostic(),
        json!({
            "kind":"incomplete_tool_call",
            "tool_arguments": {
                "argument_bytes":8,"json_line":1,"json_column":8,"json_eof":true,"json_syntax":false,
                "complete_json_values":0,"chat_fragments":1,"unindexed_fragments":0,
                "id_fields":1,"name_fields":1,"argument_fragments":1,
            }
        })
    );
    assert!(!format!("{error:?} {}", error.diagnostic()).contains("path"));
}

#[test]
fn chat_failure_diagnostics_count_framing_without_retaining_provider_text() {
    let request = fixture_request(64);
    for index in [None, Some(json!(null)), Some(json!(false)), Some(json!(0))] {
        for identity in [
            None,
            Some(json!(null)),
            Some(json!(false)),
            Some(json!("private-id")),
        ] {
            let mut state = Accumulator::default();
            // Establish a call first: absent/falsy continuation metadata must
            // neither erase its identity nor appear in the diagnostic.
            state.accept(
                Kind::CommandCode,
                &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"private-base","function":{"name":"write"}}]}}]}),
                &request,
            ).unwrap();
            for arguments in ["{\"private-key\":\"private-value\"}", "{}"] {
                let mut call = json!({"function":{"arguments":arguments}});
                if let Some(index) = &index {
                    call["index"] = index.clone();
                }
                if let Some(identity) = &identity {
                    call["id"] = identity.clone();
                    call["function"]["name"] = identity.clone();
                }
                state
                    .accept(
                        Kind::CommandCode,
                        &json!({"choices":[{"delta":{"tool_calls":[call]}}]}),
                        &request,
                    )
                    .unwrap();
            }
            let error = state
                .accept(
                    Kind::CommandCode,
                    &json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
                    &request,
                )
                .unwrap_err();
            assert!(error.can_retry());
            assert!(state.reply.tool_calls.is_empty());
            let diagnostic = error.diagnostic();
            let details = &diagnostic["tool_arguments"];
            assert_eq!(details["complete_json_values"], 2);
            assert_eq!(details["chat_fragments"], 3);
            assert_eq!(details["argument_fragments"], 2);
            assert_eq!(
                details["unindexed_fragments"],
                if index.as_ref().and_then(Value::as_u64).is_some() {
                    0
                } else {
                    2
                }
            );
            assert_eq!(
                details["id_fields"],
                if identity.as_ref().and_then(Value::as_str).is_some() {
                    3
                } else {
                    1
                }
            );
            assert_eq!(details["name_fields"], details["id_fields"]);
            assert_eq!(details["json_eof"], false);
            assert_eq!(details["json_syntax"], true);
            assert!(!format!("{error:?} {error} {diagnostic}").contains("private"));
        }
    }
}

#[test]
fn chat_diagnostics_preserve_independent_calls_unicode_and_falsy_arguments() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    for (index, arguments) in [
        r#"{"value":false,"n":0,"empty":"","text":"é"}"#,
        r#"{"value":null}"#,
    ]
    .into_iter()
    .enumerate()
    {
        for (fragment, chunk) in arguments.chars().enumerate() {
            let mut call = json!({"index":index,"function":{"arguments":chunk.to_string()}});
            if fragment == 0 {
                call["id"] = json!(format!("call-{index}"));
                call["function"]["name"] = json!("read");
            }
            state
                .accept(
                    Kind::CommandCode,
                    &json!({"choices":[{"delta":{"tool_calls":[call]}}]}),
                    &request,
                )
                .unwrap();
        }
    }
    let ready = state
        .accept(
            Kind::CommandCode,
            &json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            &request,
        )
        .unwrap();
    assert_eq!(ready.tools.len(), 2);
    assert_eq!(ready.tools[0].id, "call-0");
    assert_eq!(ready.tools[1].id, "call-1");
    assert_eq!(
        ready.tools[0].arguments,
        json!({"value":false,"n":0,"empty":"","text":"é"})
    );
    assert_eq!(ready.tools[1].arguments, json!({"value":null}));
}

#[test]
fn anthropic_truncation_at_message_stop_reports_an_actionable_tool_error() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call-1","name":"write","input":{}}}),
            &request,
        )
        .unwrap();
    state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"notes.txt\",\"content\":\"partial"}}),
            &request,
        )
        .unwrap();
    state
        .accept(
            Kind::Anthropic,
            &json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}),
            &request,
        )
        .unwrap();
    let error = state
        .accept(Kind::Anthropic, &json!({"type":"message_stop"}), &request)
        .unwrap_err()
        .to_string();
    assert!(error.contains("model output was truncated while generating a tool call"));
    assert!(!error.contains("notes.txt"));
}

#[test]
fn anthropic_emits_a_complete_tool_call_at_content_block_stop() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    let first = state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call-1","name":"search","input":{}}}),
            &request,
        )
        .unwrap();
    assert!(first.tools.is_empty());
    let second = state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\".\"}"}}),
            &request,
        )
        .unwrap();
    assert!(second.tools.is_empty());
    let third = state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_stop","index":1}),
            &request,
        )
        .unwrap();
    assert_eq!(
        third.tools,
        vec![ToolCall {
            id: "call-1".into(),
            name: "search".into(),
            arguments: json!({"path":"."}),
        }]
    );
    let stop = state
        .accept(Kind::Anthropic, &json!({"type":"message_stop"}), &request)
        .unwrap();
    assert!(
        stop.tools.is_empty(),
        "a ready call is emitted at most once"
    );
}

#[test]
fn chat_captures_reasoning_content_without_mixing_it_into_text() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    let update = state
        .accept(
            Kind::OpenCodeGo,
            &json!({"choices":[{"delta":{"content":"answer","reasoning_content":"thinking"}}]}),
            &request,
        )
        .unwrap();
    assert_eq!(update.text, "answer");
    assert_eq!(update.reasoning, "thinking");
}

#[test]
fn anthropic_captures_thinking_deltas() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    let update = state
        .accept(
            Kind::Anthropic,
            &json!({"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"consider this"}}),
            &request,
        )
        .unwrap();
    assert_eq!(update.reasoning, "consider this");
    assert!(update.text.is_empty());
}

fn deepseek_plan() -> ReasoningPlan {
    ReasoningPlan::from_discovery(
        "deepseek-v4.1-flash",
        &["low".into(), "high".into(), "max".into()],
    )
    .unwrap()
}

fn reasoned_request(reply: &Reply) -> Request {
    Request {
        system: "fixture".into(),
        messages: vec![
            Message::user("hello"),
            Message::assistant(reply),
            Message::tool("call-1", "result", false),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 64,
    }
}

fn assistant_reply() -> Reply {
    Reply {
        text: "checking".into(),
        reasoning: "inspect the fixture first".into(),
        tool_calls: vec![ToolCall {
            id: "call-1".into(),
            name: "read".into(),
            arguments: json!({"path":"fixture"}),
        }],
        ..Default::default()
    }
}

#[test]
fn deepseek_chat_replays_prior_reasoning_on_assistant_tool_turns() {
    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(deepseek_plan()))
        .payload(&reasoned_request(&assistant_reply()))
        .unwrap();
    assert_eq!(
        body["messages"][2]["reasoning_content"],
        json!("inspect the fixture first")
    );
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], json!("call-1"));
    assert!(body["messages"][0].get("reasoning_content").is_none());
    assert!(body["messages"][1].get("reasoning_content").is_none());
    assert!(body["messages"][3].get("reasoning_content").is_none());
}

#[test]
fn reasoning_replay_can_be_disabled_and_skips_empty_reasoning() {
    let request = reasoned_request(&assistant_reply());
    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(deepseek_plan()))
        .with_reasoning_replay(false)
        .payload(&request)
        .unwrap();
    assert!(body["messages"][2].get("reasoning_content").is_none());

    let mut reply = assistant_reply();
    reply.reasoning.clear();
    let body = provider(Kind::OpenCodeGo, "deepseek-v4.1-flash")
        .with_reasoning_plan(Some(deepseek_plan()))
        .payload(&reasoned_request(&reply))
        .unwrap();
    assert!(body["messages"][2].get("reasoning_content").is_none());
}

#[test]
fn anthropic_never_replays_reasoning_content() {
    let body = provider(Kind::Anthropic, "claude-opus-4-6")
        .payload(&reasoned_request(&assistant_reply()))
        .unwrap();
    assert!(!body.to_string().contains("reasoning_content"));
}

#[test]
fn chat_cached_prompt_tokens_are_not_counted_twice() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    state
        .accept(
            Kind::OpenAi,
            &json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{
                "prompt_tokens":100,
                "completion_tokens":5,
                "prompt_tokens_details":{"cached_tokens":60}
            }}),
            &request,
        )
        .unwrap();
    assert!(state.finished);
    assert_eq!(state.reply.usage.input_tokens, 40);
    assert_eq!(state.reply.usage.cache_read_tokens, 60);
    assert_eq!(state.reply.usage.output_tokens, 5);
    let prompt = state.reply.usage.input_tokens
        + state.reply.usage.cache_read_tokens
        + state.reply.usage.cache_write_tokens;
    assert_eq!(
        prompt, 100,
        "the prompt total stays the provider's prompt_tokens"
    );
}

#[test]
fn deepseek_cache_hits_use_the_same_prompt_total_convention() {
    for kind in [Kind::OpenAi, Kind::OpenCode, Kind::OpenCodeGo] {
        for details in [
            json!(null),
            json!({"cached_tokens": 0}),
            json!({"cached_tokens": 20}),
        ] {
            let cached = details["cached_tokens"].as_u64().unwrap_or(60);
            let mut state = Accumulator::default();
            state
                .accept(
                    kind,
                    &json!({"usage": {
                        "prompt_tokens": 100, "completion_tokens": 5,
                        "prompt_cache_hit_tokens": 60, "prompt_cache_miss_tokens": 40,
                        "prompt_tokens_details": details
                    }}),
                    &fixture_request(64),
                )
                .unwrap();
            assert_eq!(state.reply.usage.cache_read_tokens, cached);
            assert_eq!(state.reply.usage.input_tokens, 100 - cached);
            assert_eq!(state.reply.usage.prompt_tokens(), 100);
            assert_eq!(state.reply.usage.output_tokens, 5);
        }
    }
}

#[test]
fn responses_cached_prompt_tokens_are_not_counted_twice() {
    let mut state = Accumulator::default();
    state
        .accept(
            Kind::Codex,
            &json!({"type":"response.completed","response":{
                "status":"completed",
                "output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],
                "usage":{
                    "input_tokens":100,
                    "output_tokens":5,
                    "input_tokens_details":{"cached_tokens":60}
                }
            }}),
            &fixture_request(64),
        )
        .unwrap();
    assert_eq!(state.reply.usage.input_tokens, 40);
    assert_eq!(state.reply.usage.cache_read_tokens, 60);
    assert_eq!(state.reply.usage.output_tokens, 5);
    assert_eq!(
        state.reply.usage.input_tokens + state.reply.usage.cache_read_tokens,
        100
    );
}

#[test]
fn reasoning_replay_does_not_change_final_reply_semantics() {
    let request = fixture_request(64);
    let mut state = Accumulator::default();
    let update = state
        .accept(
            Kind::OpenCodeGo,
            &json!({"choices":[{"delta":{"content":"answer","reasoning_content":"plan"}}]}),
            &request,
        )
        .unwrap();
    assert_eq!(update.text, "answer");
    assert_eq!(update.reasoning, "plan");
    state
        .accept(
            Kind::OpenCodeGo,
            &json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
            &request,
        )
        .unwrap();
    assert!(state.finished);
    assert!(state.reply.tool_calls.is_empty());
    assert!(state.reply.provider_data.is_none());
}
