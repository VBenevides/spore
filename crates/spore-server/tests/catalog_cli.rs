use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
};

fn server(home: &Path, state: &Path, args: &[&str]) -> Command {
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .args(args)
        .arg("--workspace")
        .arg(workspace)
        .arg("--state-dir")
        .arg(state)
        .env("HOME", home)
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENCODE_GO_API_KEY")
        .env_remove("SPORE_MODEL_CATALOG_URL")
        .env_remove("SPORE_MODEL_CATALOG_REFRESH");
    command
}

fn private(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn json_line(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Serve one catalog answer on a loopback port and return the base URL.
fn catalog(body: String) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://{}/api/models/providers",
        listener.local_addr().unwrap()
    );
    let task = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0; 65536];
        let read = socket.read(&mut buffer).unwrap();
        let request = String::from_utf8_lossy(&buffer[..read]).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"cli\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).unwrap();
        request
    });
    (base, task)
}

#[test]
fn catalog_lists_nothing_before_any_refresh_and_names_itself_in_help() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    private(root.path());
    let listed = json_line(&server(root.path(), &state, &["catalog"]).output().unwrap());
    assert_eq!(listed["sources"], json!([]));
    assert_eq!(listed["refreshed"], Value::Null);
    let help = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .arg("--help")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&help.stderr);
    assert!(text.contains("catalog [--refresh]"), "{text}");
    assert!(text.contains("SPORE_MODEL_CATALOG_REFRESH"), "{text}");
}

#[test]
fn a_manual_refresh_stores_new_models_for_a_configured_route_only() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    private(root.path());
    let body = json!([{
        "id": "cli-added-go",
        "name": "CLI Added Go",
        "type": "chat",
        "provider": "opencode-go",
        "api": "openai-completions",
        "reasoning": false,
        "contextWindow": 262144,
        "maxTokens": 32768,
    }])
    .to_string();
    let (base, request) = catalog(body);
    let output = server(root.path(), &state, &["catalog", "--refresh"])
        .env("OPENCODE_GO_API_KEY", "cli-fixture-key")
        .env("SPORE_MODEL_CATALOG_URL", &base)
        .output()
        .unwrap();
    let result = json_line(&output);
    assert_eq!(result["refreshed"]["checked"], 1, "{result}");
    assert_eq!(result["refreshed"]["failed"], json!([]));
    assert_eq!(result["sources"][0]["source"], "opencode-go");
    assert_eq!(
        result["sources"][0]["models"],
        json!([{"route": "opencode-go", "id": "cli-added-go"}])
    );
    let request = request.join().unwrap();
    assert!(
        request.starts_with("GET /api/models/providers/opencode-go "),
        "{request}"
    );
    let lower = request.to_ascii_lowercase();
    assert!(!lower.contains("authorization") && !lower.contains("cli-fixture-key"));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("cli-fixture-key"));
    // A later command in a new process reads the stored result without the network.
    let again = json_line(&server(root.path(), &state, &["catalog"]).output().unwrap());
    assert_eq!(again["sources"][0]["models"][0]["id"], "cli-added-go");
    assert_eq!(again["sources"].as_array().unwrap().len(), 1);
}

#[test]
fn a_read_only_host_stops_a_manual_refresh_from_writing() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    private(root.path());
    let output = server(
        root.path(),
        &state,
        &["catalog", "--refresh", "--read-only-host"],
    )
    .env("OPENCODE_GO_API_KEY", "cli-fixture-key")
    .env("SPORE_MODEL_CATALOG_URL", "http://127.0.0.1:9/never")
    .output()
    .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("read-only host inspection"), "{text}");
    assert!(!state.join("model-catalog.json").exists());
}
