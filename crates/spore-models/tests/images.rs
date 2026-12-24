use spore_models::http::{HttpProvider, Kind};
use spore_models::{ImagePart, MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, MAX_TOTAL_IMAGE_BYTES};
use spore_models::{Message, ModelInfo, Request, ToolDefinition};

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0x00];
const WEBP: &[u8] = b"RIFF\x00\x00\x00\x00WEBPVP8 ";

fn part(media_type: &str) -> ImagePart {
    let bytes = match media_type {
        "image/png" => PNG,
        "image/jpeg" => JPEG,
        _ => WEBP,
    };
    ImagePart::new(media_type, bytes, Some("shot.png")).unwrap()
}

fn request(images: Vec<ImagePart>) -> Request {
    Request {
        system: "system".into(),
        messages: vec![Message::user("look").with_image(images[0].clone())]
            .into_iter()
            .chain(
                images[1..]
                    .iter()
                    .cloned()
                    .map(|image| Message::user("more").with_image(image)),
            )
            .collect(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read".into(),
            parameters: serde_json::json!({"type":"object"}),
        }],
        max_output_tokens: 64,
    }
}

#[test]
fn image_parts_reject_a_wrong_type_bad_base64_and_oversized_payloads() {
    assert!(ImagePart::new("image/gif", PNG, None).is_err());
    assert!(ImagePart::new("image/png", JPEG, None).is_err());
    assert!(ImagePart::new("image/jpeg", PNG, None).is_err());
    assert!(ImagePart::new("image/webp", PNG, None).is_err());
    assert!(ImagePart::new("image/png", &[0x89, b'P', b'N'], None).is_err());
    assert!(ImagePart::new("image/png", &vec![0u8; MAX_IMAGE_BYTES + 1], None).is_err());
    let mut tampered = part("image/png");
    tampered.data.push_str("!!!not-base64");
    assert!(tampered.validate().is_err());
    let mut absolute = part("image/png");
    absolute.source = Some("/etc/passwd".into());
    assert!(absolute.validate().is_err());
    let labelled = part("image/jpeg");
    assert_eq!(labelled.source.as_deref(), Some("shot.png"));
    assert_eq!(labelled.bytes().unwrap(), JPEG);
    assert_eq!(labelled.digest().len(), 64);
    assert!(!format!("{labelled:?}").is_empty());
}

#[test]
fn validated_image_lengths_and_incremental_digests_match_existing_identities() {
    use sha2::{Digest, Sha256};
    let mut message = Message::user("images");
    let mut expected_len = 0;
    for media_type in ["image/png", "image/jpeg", "image/webp"] {
        let image = part(media_type);
        let expected_digest = format!(
            "{:x}",
            Sha256::digest(format!("{}:{}", image.media_type, image.data).as_bytes())
        );
        assert_eq!(image.digest(), expected_digest);
        expected_len += image.bytes().unwrap().len();
        message.images.push(image);
    }
    assert_eq!(message.images_bytes().unwrap(), expected_len);
    message.images[0].data.push('!');
    assert!(message.images_bytes().is_err());
}

#[test]
fn deserialized_images_enforce_the_decoded_byte_limit_exactly() {
    use base64::Engine;
    for size in [MAX_IMAGE_BYTES, MAX_IMAGE_BYTES + 1] {
        let mut bytes = vec![0; size];
        bytes[..PNG.len()].copy_from_slice(PNG);
        let image: ImagePart = serde_json::from_value(serde_json::json!({
            "media_type": "image/png",
            "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            "source": null
        }))
        .unwrap();
        assert_eq!(image.validate().is_ok(), size <= MAX_IMAGE_BYTES);
        assert_eq!(
            Message::user("look")
                .with_image(image)
                .images_bytes()
                .is_ok(),
            size <= MAX_IMAGE_BYTES
        );
    }
}

#[test]
fn request_bounds_limit_the_count_and_total_size() {
    let model = ModelInfo::default();
    let four = request(vec![part("image/png"); MAX_IMAGES_PER_MESSAGE]);
    assert!(four.check_budget(&model).is_ok());
    let mut five = request(vec![part("image/png")]);
    for _ in 0..MAX_IMAGES_PER_MESSAGE {
        five.messages[0].images.push(part("image/jpeg"));
    }
    assert!(five.check_images().is_err());
    // One message cannot carry more than the count limit even if the total is small.
    let mut crowded = Message::user("many");
    for _ in 0..=MAX_IMAGES_PER_MESSAGE {
        crowded.images.push(part("image/png"));
    }
    let mut request = request(vec![part("image/png")]);
    request.messages.push(crowded);
    assert!(request.check_images().is_err());
    assert_eq!(MAX_TOTAL_IMAGE_BYTES, MAX_IMAGE_BYTES * 4);
}

#[test]
fn openai_chat_maps_images_to_typed_content_parts() {
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "gpt",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    assert!(provider.supports_images());
    let payload = provider.payload(&request(vec![part("image/png")])).unwrap();
    let content = &payload["messages"][1]["content"];
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[0]["text"], "look");
    assert_eq!(content[1]["type"], "image_url");
    assert!(
        content[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    // A text-only message keeps the plain string form.
    let plain = provider.payload(&request(vec![part("image/png")])).unwrap();
    assert_eq!(plain["messages"][0]["content"], "system");
}

#[test]
fn anthropic_maps_images_to_image_blocks() {
    let provider = HttpProvider::new(
        Kind::Anthropic,
        "claude",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    let payload = provider
        .payload(&request(vec![part("image/jpeg")]))
        .unwrap();
    let blocks = payload["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["source"]["type"], "base64");
    assert_eq!(blocks[0]["source"]["media_type"], "image/jpeg");
    assert_eq!(blocks[1]["type"], "text");
}

#[test]
fn responses_routes_and_tool_results_refuse_images() {
    // An explicit responses endpoint selects the responses route.
    let responses = HttpProvider::new(
        Kind::OpenAi,
        "gpt",
        spore_models::auth::Secret::new("k"),
        Some("https://api.openai.com/v1/responses"),
        None,
    )
    .unwrap();
    assert!(!responses.supports_images());
    let error = responses
        .payload(&request(vec![part("image/png")]))
        .expect_err("responses route must refuse images");
    assert!(error.to_string().contains("does not accept image input"));
    let codex = HttpProvider::new(
        Kind::Codex,
        "gpt",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    assert!(codex.supports_images());
    // A tool result cannot carry an image on any route.
    let mut message = Message::tool("call-1", "result", false);
    message.images.push(part("image/png"));
    let mut request = request(vec![part("image/png")]);
    request.messages.push(message);
    let chat = HttpProvider::new(
        Kind::OpenAi,
        "gpt",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    assert!(chat.payload(&request).is_err());
}

#[test]
fn codex_maps_images_to_input_image() {
    let provider = HttpProvider::new(
        Kind::Codex,
        "gpt-6.1-sol",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    let payload = provider.payload(&request(vec![part("image/png")])).unwrap();
    let content = payload["input"][0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "input_text");
    assert_eq!(content[0]["text"], "look");
    assert_eq!(content[1]["type"], "input_image");
    assert!(
        content[1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}

#[test]
fn codex_accepts_historical_image_with_later_text_prompt() {
    let provider = HttpProvider::new(
        Kind::Codex,
        "gpt-6.1-sol",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    let mut request = request(vec![part("image/png")]);
    request.messages = vec![
        Message::user("earlier screenshot").with_image(part("image/png")),
        Message::user("run /skill:format-commit"),
    ]
    .into();
    let payload = provider.payload(&request).unwrap();
    let input = payload["input"].as_array().unwrap();
    assert_eq!(input[0]["content"][0]["type"], "input_text");
    assert_eq!(input[0]["content"][1]["type"], "input_image");
    assert!(
        input[0]["content"][1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert_eq!(input[1]["content"][0]["type"], "input_text");
    assert_eq!(input[1]["content"][0]["text"], "run /skill:format-commit");
}

#[test]
fn codex_maps_image_only_user_message() {
    let provider = HttpProvider::new(
        Kind::Codex,
        "gpt-6.1-sol",
        spore_models::auth::Secret::new("k"),
        None,
        None,
    )
    .unwrap();
    let mut request = request(vec![part("image/png")]);
    request.messages = vec![Message::user("").with_image(part("image/png"))].into();
    let payload = provider.payload(&request).unwrap();
    let content = payload["input"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "input_image");
    assert!(
        content[0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    // Images are only valid on user messages.
    let mut assistant = Message::user("assistant");
    assistant.role = "assistant".into();
    assistant.images.push(part("image/png"));
    request.messages = vec![assistant].into();
    let error = provider
        .payload(&request)
        .expect_err("assistant images must be refused");
    assert!(
        error
            .to_string()
            .contains("only permitted on user messages")
    );
}

#[test]
fn request_strip_images_removes_all_attachments() {
    let mut image_only = Message::user("");
    image_only.images.push(part("image/png"));
    let mut mixed = Message::user("keep this text").with_image(part("image/jpeg"));
    mixed.provider_data = Some(serde_json::json!({"spore_reasoning": "keep"}));
    mixed.tool_calls.push(spore_models::ToolCall {
        id: "call-1".into(),
        name: "read".into(),
        arguments: serde_json::json!({"path": "a"}),
    });
    let mut request = Request {
        system: "system".into(),
        messages: vec![image_only, mixed].into(),
        tools: vec![],
        max_output_tokens: 64,
    };
    let text = request.messages[1].text.clone();
    let tool_calls = request.messages[1].tool_calls.clone();
    let provider_data = request.messages[1].provider_data.clone();

    assert_eq!(request.strip_images(), 2);
    assert!(!request.has_images());
    assert!(
        request
            .messages
            .iter()
            .all(|message| message.images.is_empty())
    );
    assert_eq!(request.messages[0].text, "");
    assert_eq!(request.messages[1].text, text);
    assert_eq!(request.messages[1].tool_calls, tool_calls);
    assert_eq!(request.messages[1].provider_data, provider_data);
    assert_eq!(request.strip_images(), 0);
}
