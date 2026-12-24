use serde_json::json;
use spore_protocol::{Command, decode_request};

#[test]
fn installs_accept_only_catalog_names_not_paths_or_urls() {
    for name in ["typst", "ouro"] {
        let frame = serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":"install", "method":"install_extension", "params":{"name":name}})).unwrap();
        assert!(
            matches!(decode_request(&frame).unwrap().command, Command::InstallExtension { name: actual } if actual == name)
        );
    }
    for name in [
        "",
        "other",
        "Typst",
        "../ouro",
        "/bin/ouro",
        "https://example.com/installer",
    ] {
        let frame = serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":"install", "method":"install_extension", "params":{"name":name}})).unwrap();
        assert!(decode_request(&frame).is_err(), "{name}");
    }
}
