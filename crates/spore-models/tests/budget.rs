use spore_models::{ImagePart, MAX_IMAGES_PER_MESSAGE, Message, ModelInfo, Request};

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];

fn request(text: &str, max_output_tokens: usize) -> Request {
    Request {
        system: "system".into(),
        messages: vec![Message::user(text)].into(),
        tools: vec![],
        max_output_tokens,
    }
}

fn image() -> ImagePart {
    ImagePart::new("image/png", PNG, None).unwrap()
}

#[test]
fn local_estimate_excludes_opaque_provider_replay_without_mutating_the_request() {
    let plain = request("User-visible context", 100);
    let mut replay = plain.clone();
    let metadata = serde_json::json!([
        {"type":"reasoning", "encrypted_content":"opaque".repeat(200_000)}
    ]);
    replay.messages[0].provider_data = Some(metadata.clone());
    assert_eq!(replay.estimated_tokens(), plain.estimated_tokens());
    assert_eq!(replay.messages[0].provider_data, Some(metadata));
    replay.messages[0]
        .text
        .push_str(&"visible context ".repeat(100));
    assert!(replay.estimated_tokens() > plain.estimated_tokens());
}

#[test]
fn borrowed_estimate_matches_the_previous_serialized_content() {
    fn previous_estimate(request: &Request) -> usize {
        let mut content = request.clone();
        for message in &mut content.messages {
            message.provider_data = None;
        }
        serde_json::to_vec(&content)
            .unwrap()
            .len()
            .div_ceil(4)
            .saturating_add(request.messages.len() * 16)
    }
    for text in [
        "",
        "ASCII",
        "é界🦀",
        "quotes: \" and newline\n",
        &"context ".repeat(4096),
    ] {
        let mut request = request(text, 100);
        request.messages[0].images.push(image());
        request.messages[0].provider_data =
            Some(serde_json::json!({"opaque": "x".repeat(100_000)}));
        request.messages.push(
            serde_json::from_value(serde_json::json!({
                "role": "assistant", "text": "", "tool_calls": [
                    {"id": "call", "name": "read", "arguments": {"path": "file.rs"}}
                ], "tool_call_id": null, "is_error": false, "images": [], "provider_data": null
            }))
            .unwrap(),
        );
        request.messages.push(serde_json::from_value(serde_json::json!({
            "role": "tool", "text": "failure", "tool_calls": [],
            "tool_call_id": "call", "is_error": true, "images": [], "provider_data": {"hidden": true}
        })).unwrap());
        request.tools.push(spore_models::ToolDefinition {
            name: "read".into(), description: "Read a file".into(),
            parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        });
        assert_eq!(request.estimated_tokens(), previous_estimate(&request));
        request.messages[0].images.clear();
        assert_eq!(request.estimated_tokens(), previous_estimate(&request));
        request.messages.clear();
        assert_eq!(request.estimated_tokens(), previous_estimate(&request));
    }
}

#[test]
fn context_overflow_is_left_to_the_provider_but_output_and_image_limits_still_apply() {
    let model = ModelInfo::default();
    let oversized = request(&"x".repeat(140_000), 100);
    assert!(oversized.estimated_tokens() + oversized.max_output_tokens > model.context_tokens);
    assert!(oversized.check_budget(&model).is_ok());

    let zero = request("hello", 0);
    assert_eq!(
        zero.check_budget(&model).unwrap_err().to_string(),
        "invalid model request: request output budget must be positive"
    );
    let over_output = request("hello", model.output_tokens + 1);
    assert_eq!(
        over_output.check_budget(&model).unwrap_err().to_string(),
        "invalid model request: request output budget exceeds the model output limit"
    );

    let mut crowded = request("look", 100);
    crowded.messages[0].images = (0..=MAX_IMAGES_PER_MESSAGE).map(|_| image()).collect();
    assert!(crowded.check_budget(&model).is_err());
}
