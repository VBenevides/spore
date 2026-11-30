//! Round trips for the shared reply renderer. The proxy adapter uses these shapes.
use serde_json::{Value, json};
use spore_models::render::{self, Stream, Wire};
use spore_models::{Reply, ToolCall, Usage};

fn reply() -> Reply {
    Reply {
        text: "Hello world".into(),
        tool_calls: vec![ToolCall {
            id: "call_1".into(),
            name: "exec".into(),
            arguments: json!({"command": "true"}),
        }],
        usage: Usage {
            input_tokens: 10,
            output_tokens: 3,
            cache_read_tokens: 2,
            cache_write_tokens: 1,
        },
        ..Reply::default()
    }
}

fn streamed(wire: Wire, include_usage: bool) -> String {
    let mut stream = Stream::new(wire, "id_1".into(), "model-1".into(), 7, include_usage);
    let mut text = stream.start();
    text += &stream.text("Hello").unwrap();
    text += &stream.text(" world").unwrap();
    text += &stream.finish(&reply()).unwrap();
    text
}

#[test]
fn each_wire_shape_renders_text_tools_and_usage() {
    let chat = render::reply(Wire::Chat, &reply(), "model-1", "id_1", 7);
    assert_eq!(chat["object"], "chat.completion");
    assert_eq!(chat["choices"][0]["message"]["content"], "Hello world");
    assert_eq!(chat["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        chat["choices"][0]["message"]["tool_calls"][0]["id"],
        "call_1"
    );
    assert_eq!(chat["usage"]["prompt_tokens"], 13);
    assert_eq!(chat["usage"]["prompt_tokens_details"]["cached_tokens"], 2);

    let responses = render::reply(Wire::Responses, &reply(), "model-1", "id_1", 7);
    assert_eq!(responses["object"], "response");
    assert_eq!(responses["status"], "completed");
    assert_eq!(responses["output"][0]["content"][0]["text"], "Hello world");
    assert_eq!(responses["output"][1]["call_id"], "call_1");
    assert_eq!(responses["usage"]["input_tokens"], 13);
    assert_eq!(responses["usage"]["output_tokens"], 3);

    let messages = render::reply(Wire::Messages, &reply(), "model-1", "id_1", 7);
    assert_eq!(messages["type"], "message");
    assert_eq!(messages["content"][0]["text"], "Hello world");
    assert_eq!(messages["content"][1]["type"], "tool_use");
    assert_eq!(messages["stop_reason"], "tool_use");
    assert_eq!(messages["usage"]["input_tokens"], 10);
    assert_eq!(messages["usage"]["cache_read_input_tokens"], 2);
}

#[test]
fn empty_text_with_tools_renders_a_null_chat_content() {
    let mut value = reply();
    value.text.clear();
    let chat = render::reply(Wire::Chat, &value, "model-1", "id_1", 7);
    assert_eq!(chat["choices"][0]["message"]["content"], Value::Null);
    assert!(
        render::reply(Wire::Messages, &value, "model-1", "id_1", 7)["content"][0]["type"]
            == "tool_use"
    );
}

#[test]
fn a_truncated_reply_reports_the_length_stop_reason() {
    let mut value = reply();
    value.truncated = true;
    let responses = render::reply(Wire::Responses, &value, "model-1", "id_1", 7);
    assert_eq!(responses["status"], "incomplete");
    assert_eq!(
        responses["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    assert_eq!(
        render::reply(Wire::Chat, &value, "model-1", "id_1", 7)["choices"][0]["finish_reason"],
        "length"
    );
    assert_eq!(
        render::reply(Wire::Messages, &value, "model-1", "id_1", 7)["stop_reason"],
        "max_tokens"
    );
}

#[test]
fn each_stream_starts_delivers_text_and_terminates() {
    let chat = streamed(Wire::Chat, true);
    assert!(chat.contains("chat.completion.chunk"));
    assert!(chat.contains("Hello"));
    assert!(chat.contains("tool_calls"));
    assert!(chat.contains("\"usage\""));
    assert!(chat.trim_end().ends_with("data: [DONE]"));

    let responses = streamed(Wire::Responses, false);
    assert!(responses.contains("event: response.created"));
    assert!(responses.contains("event: response.output_text.delta"));
    assert!(responses.contains("event: response.function_call_arguments.done"));
    assert!(responses.trim_end().ends_with("}"));
    assert!(responses.contains("event: response.completed"));

    let messages = streamed(Wire::Messages, false);
    assert!(messages.contains("event: message_start"));
    assert!(messages.contains("event: content_block_delta"));
    assert!(messages.contains("\"type\":\"tool_use\""));
    assert!(
        messages
            .trim_end()
            .ends_with("data: {\"type\":\"message_stop\"}")
    );
}

#[test]
fn the_stream_refuses_a_reply_that_changes_during_the_run() {
    let mut stream = Stream::new(Wire::Chat, "id".into(), "m".into(), 0, false);
    stream.text("Hello").unwrap();
    let mut changed = reply();
    changed.text = "Different".into();
    assert_eq!(
        stream.finish(&changed),
        Err("Provider output changed during streaming")
    );
    let mut oversized = Stream::new(Wire::Chat, "id".into(), "m".into(), 0, false);
    assert_eq!(
        oversized.text(&"x".repeat(8 * 1024 * 1024 + 1)),
        Err("Provider output exceeds the size limit")
    );
}

#[test]
fn an_error_event_uses_the_wire_encoding() {
    let mut stream = Stream::new(Wire::Chat, "id".into(), "m".into(), 0, false);
    let chat_error = stream.error("failed");
    assert!(chat_error.starts_with("data: {"));
    assert!(chat_error.contains("\"type\":\"error\""));
    let mut stream = Stream::new(Wire::Messages, "id".into(), "m".into(), 0, false);
    assert!(stream.error("failed").starts_with("event: error"));
}
