//! Per-session sandbox backend on the wire.
use serde_json::json;
use spore_protocol::decode_request;

fn request(params: serde_json::Value) -> Result<spore_protocol::Request, String> {
    let frame = json!({"jsonrpc": "2.0", "id": "1", "method": "set_sandbox", "params": params});
    decode_request(frame.to_string().as_bytes()).map_err(|error| error.to_string())
}

#[test]
fn a_known_backend_is_accepted() {
    for name in ["none", "bubblewrap", "docker", "podman"] {
        request(json!({"backend": name})).unwrap();
    }
    request(json!({})).unwrap();
    request(json!({"reset": true})).unwrap();
}

#[test]
fn an_unknown_backend_is_refused() {
    for name in ["yolo", "", "bubblewrap ", "Bubblewrap"] {
        assert!(
            request(json!({"backend": name})).is_err(),
            "{name:?} is refused"
        );
    }
}

#[test]
fn reset_with_a_backend_is_refused() {
    assert!(request(json!({"backend": "none", "reset": true})).is_err());
}

#[test]
fn the_method_name_is_part_of_the_command_contract() {
    assert!(spore_protocol::ALL_COMMAND_METHODS.contains(&"set_sandbox"));
    let decoded = request(json!({"backend": "none"})).unwrap();
    assert!(matches!(
        decoded.command,
        spore_protocol::Command::SetSandbox {
            backend: Some(ref name),
            reset: false
        } if name == "none"
    ));
}
