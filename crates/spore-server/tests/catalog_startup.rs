use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

fn private(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn catalog_body(id: &str) -> String {
    json!([{
        "id": id,
        "name": "Startup Added",
        "type": "chat",
        "provider": "opencode-go",
        "api": "openai-completions",
        "reasoning": true,
        "contextWindow": 333_000,
        "maxTokens": 33_000,
        "thinkingLevelMap": {"off": null, "low": "low", "high": "high"},
    }])
    .to_string()
}

/// Answer every catalog request with the same body and count the requests.
fn catalog(body: String) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://{}/api/models/providers",
        listener.local_addr().unwrap()
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { return };
            let mut buffer = [0; 65536];
            let read = socket.read(&mut buffer).unwrap_or(0);
            let _ = sender.send(String::from_utf8_lossy(&buffer[..read]).to_string());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    (base, receiver)
}

struct Running {
    child: Child,
    input: ChildStdin,
    output: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

fn start(root: &Path, state: &Path, environment: &[(&str, &str)], flags: &[&str]) -> Running {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .args(["--backend", "none", "--no-delegate"])
        .args(flags)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(state)
        .env("HOME", root)
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENCODE_GO_API_KEY")
        .env_remove("SPORE_MODEL_CATALOG_REFRESH");
    for (name, value) in environment {
        command.env(name, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap()).lines();
    Running {
        child,
        input,
        output,
    }
}

impl Running {
    async fn call(&mut self, id: &str, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), self.output.next_line())
                .await
                .expect("server answers")
                .unwrap()
                .expect("server stays open");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    async fn finish(mut self) {
        let stopped = self.call("stop", "shutdown", Value::Null).await;
        assert!(stopped.get("result").is_some(), "{stopped}");
        // The server exits once its input closes.
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("server exits after shutdown")
            .unwrap();
        assert!(status.success());
    }
}

fn listed(models: &Value, id: &str) -> Option<Value> {
    models["result"]["models"]
        .as_array()?
        .iter()
        .find(|model| model["id"] == id)
        .cloned()
}

async fn wait_for_store(state: &Path) -> Value {
    let file: PathBuf = state.join("model-catalog.json");
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&file)
            && let Ok(value) = serde_json::from_str::<Value>(&text)
        {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the background refresh did not write the store");
}

#[tokio::test]
async fn startup_refreshes_in_the_background_and_the_next_start_lists_the_model_offline() {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let state = root.path().join("state");
    let (base, requests) = catalog(catalog_body("startup-added-go"));
    let environment = [
        ("OPENCODE_GO_API_KEY", "startup-fixture-key"),
        ("SPORE_MODEL_CATALOG_URL", base.as_str()),
    ];
    let mut first = start(root.path(), &state, &environment, &[]);
    // The server answers before or while the refresh runs, so startup never waits.
    let init = first
        .call("init", "initialize", json!({"version": 1}))
        .await;
    assert!(init["error"].is_null(), "{init}");
    let stored = wait_for_store(&state).await;
    assert_eq!(
        stored["sources"]["opencode-go"]["models"][0]["id"],
        "startup-added-go"
    );
    let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("GET /api/models/providers/opencode-go "),
        "{request}"
    );
    let lower = request.to_ascii_lowercase();
    assert!(!lower.contains("startup-fixture-key") && !lower.contains("authorization"));
    // Only the configured route is asked.
    assert!(
        requests.recv_timeout(Duration::from_millis(300)).is_err(),
        "an unconfigured route must cost no request"
    );
    first.finish().await;

    // A fresh discovery cache keeps the model list from contacting the provider.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        state.join("model-discovery.json"),
        json!({"version": 2, "routes": {"opencode-go": {
            "fetched_at": now,
            "models": [{"id": "startup-discovered-go", "created": null}],
        }}})
        .to_string(),
    )
    .unwrap();
    // A second start reads the stored file with no catalog server at all.
    let environment = [
        ("OPENCODE_GO_API_KEY", "startup-fixture-key"),
        ("SPORE_MODEL_CATALOG_URL", "http://127.0.0.1:9/never"),
        ("SPORE_MODEL_CATALOG_REFRESH", "off"),
    ];
    let mut second = start(root.path(), &state, &environment, &[]);
    let init = second
        .call("init", "initialize", json!({"version": 1}))
        .await;
    assert!(init["error"].is_null(), "{init}");
    let models = second.call("models", "list_models", Value::Null).await;
    let row = listed(&models, "startup-added-go").expect("the stored model is listed");
    assert_eq!(row["provider"], "opencode-go");
    assert_eq!(row["context_tokens"], 333_000);
    assert_eq!(row["output_tokens"], 33_000);
    // The map removes "off", and unlisted lower levels keep their own names.
    assert_eq!(
        row["reasoning_efforts"],
        json!(["minimal", "low", "medium", "high"])
    );
    // A discovered model that carries no metadata is unknown, not "none".
    let discovered = listed(&models, "startup-discovered-go").expect("the cached model is listed");
    let label = discovered["label"].as_str().unwrap();
    assert!(label.contains("reasoning: unknown"), "{label}");
    assert!(label.contains("ctx ? / out ?"), "{label}");
    let label = row["label"].as_str().unwrap();
    assert!(label.contains("Startup Added"), "{label}");
    assert!(label.contains("ctx 333k / out 33k"), "{label}");
    second.finish().await;
}

#[tokio::test]
async fn the_opt_out_and_a_script_fixture_make_no_request() {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let (base, requests) = catalog(catalog_body("never-fetched-go"));
    let environment = [
        ("OPENCODE_GO_API_KEY", "optout-fixture-key"),
        ("SPORE_MODEL_CATALOG_URL", base.as_str()),
        ("SPORE_MODEL_CATALOG_REFRESH", "off"),
    ];
    let state = root.path().join("optout");
    let mut running = start(root.path(), &state, &environment, &[]);
    let init = running
        .call("init", "initialize", json!({"version": 1}))
        .await;
    assert!(init["error"].is_null(), "{init}");
    running.finish().await;
    assert!(!state.join("model-catalog.json").exists());
    assert!(requests.recv_timeout(Duration::from_millis(300)).is_err());

    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let environment = [
        ("OPENCODE_GO_API_KEY", "script-fixture-key"),
        ("SPORE_MODEL_CATALOG_URL", base.as_str()),
    ];
    let state = root.path().join("scripted");
    let mut running = start(
        root.path(),
        &state,
        &environment,
        &["--script", script.to_str().unwrap()],
    );
    let init = running
        .call("init", "initialize", json!({"version": 1}))
        .await;
    assert!(init["error"].is_null(), "{init}");
    running.finish().await;
    assert!(!state.join("model-catalog.json").exists());
    assert!(requests.recv_timeout(Duration::from_millis(300)).is_err());
}

#[tokio::test]
async fn a_saved_thinking_level_survives_for_a_model_that_only_the_store_knows() {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let state = root.path().join("state");
    private(&state);
    // The saved route names a model the bundle lacks. Loading the file clamps a
    // level to the model's levels, so the stored model must be known by then.
    let model = json!({
        "provider": "opencode-go",
        "id": "stored-level-go",
        "name": "Stored Level",
        "api": "openai-chat",
        "context_tokens": 300_000,
        "output_tokens": 30_000,
        "reasoning": true,
        "thinking_level_map": {"low": "low", "high": "high"},
    });
    std::fs::write(
        state.join("model-catalog.json"),
        json!({"version": 1, "sources": {"opencode-go": {"checked_at": 1, "models": [model]}}})
            .to_string(),
    )
    .unwrap();
    let config = state.join("config.yml");
    std::fs::write(
        &config,
        "default_models:\n  primary:\n    provider: opencode-go\n    model: stored-level-go\n    thinking: high\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let environment = [
        ("OPENCODE_GO_API_KEY", "level-fixture-key"),
        ("SPORE_MODEL_CATALOG_REFRESH", "off"),
    ];
    let mut running = start(root.path(), &state, &environment, &[]);
    let init = running
        .call("init", "initialize", json!({"version": 1}))
        .await;
    assert!(init["error"].is_null(), "{init}");
    let snapshot = &init["result"]["state"];
    assert_eq!(snapshot["model"], "stored-level-go", "{snapshot}");
    assert_eq!(snapshot["reasoning_effort"], "high", "{snapshot}");
    assert_eq!(
        snapshot["default_models"]["primary"]["thinking"], "high",
        "{snapshot}"
    );
    running.finish().await;
}
