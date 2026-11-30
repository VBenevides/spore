use serde_json::{Value, json};
use spore_protocol::decode_request;
fn request(method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"jsonrpc":"2.0","id":"metadata","method":method,"params":params}))
        .unwrap()
}
#[test]
fn favorite_identity_and_operation_shapes_are_bounded() {
    assert!(
        decode_request(&request(
            "set_favorite",
            json!({"session":"valid-session","prompt_id":2,"favorite":true})
        ))
        .is_ok()
    );
    for session in [
        "".into(),
        "../other".into(),
        "x".repeat(81),
        "x".repeat(500_000),
    ] {
        assert!(
            decode_request(&request(
                "set_favorite",
                json!({"session":session,"prompt_id":2,"favorite":true})
            ))
            .is_err()
        );
    }
    for id in [json!(0), json!(-1), json!(1.5), json!("2"), Value::Null] {
        assert!(
            decode_request(&request(
                "set_favorite",
                json!({"session":"valid-session","prompt_id":id,"favorite":true})
            ))
            .is_err()
        );
    }
    for field in [
        "archived",
        "elapsed_ms",
        "usage",
        "allow_once",
        "grant",
        "credential",
    ] {
        assert!(
            decode_request(&request(
                "set_favorite",
                json!({"session":"valid-session","prompt_id":2,"favorite":true,field:true})
            ))
            .is_err()
        );
    }
    for method in ["archive_page", "set_duration", "set_page_metadata"] {
        assert!(decode_request(&request(method, json!({}))).is_err());
    }
    for direction in [-128, 0, 2, 127] {
        assert!(
            decode_request(&request(
                "read_favorite",
                json!({"session":"valid-session","prompt_id":2,"direction":direction})
            ))
            .is_err()
        );
    }
}
