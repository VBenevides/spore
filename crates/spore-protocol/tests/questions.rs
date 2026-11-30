use serde_json::json;
use spore_protocol::{Question, decode_request};

#[test]
fn answer_schema_rejects_authority_fields_duplicates_and_oversized_values() {
    let valid = json!({"jsonrpc":"2.0","id":"answer","method":"answer_question","params":{"question_id":"q-one","session":"session","selections":[0],"custom":null,"cancel":false}});
    assert!(decode_request(valid.to_string().as_bytes()).is_ok());
    for (key, value) in [
        ("approve", json!(true)),
        ("selections", json!([0, 0])),
        ("selections", json!([8])),
        ("custom", json!("x".repeat(2001))),
        ("cancel", json!(true)),
        ("session", json!("../other")),
    ] {
        let mut request = valid.clone();
        request["params"][key] = value;
        assert!(
            decode_request(request.to_string().as_bytes()).is_err(),
            "{key}"
        );
    }
}

#[test]
fn question_options_are_distinct_bounded_and_single_line() {
    let mut question = Question {
        id: "q-one".into(),
        session_id: "session".into(),
        text: "Choose".into(),
        options: vec!["one".into()],
        multiple: false,
        allow_custom: false,
    };
    assert!(question.validate().is_ok());
    for options in [
        vec![],
        vec!["one".into(), "one".into()],
        vec!["two\nlines".into()],
        vec!["x".repeat(257)],
        vec!["".into()],
    ] {
        question.options = options;
        assert!(question.validate().is_err());
    }
}
