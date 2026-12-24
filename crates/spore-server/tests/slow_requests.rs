//! Slow lookups and probes must not stop the server loop.
use serde_json::{Value, json};
use spore_harness::state::{auth_dir, credential_store};
use spore_models::{
    auth::{Credential, Secret},
    http::Kind,
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

/// Accept connections and never answer. The list holds the open connections.
fn silent() -> (String, Arc<Mutex<Vec<TcpStream>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let open = Arc::new(Mutex::new(Vec::new()));
    let held = open.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            held.lock().unwrap().push(stream);
        }
    });
    (url, open)
}

struct Server {
    child: Child,
    input: ChildStdin,
    output: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    seen: Vec<Value>,
}

impl Server {
    async fn start(root: &Path, script: &Value, environment: &[(&str, &str)]) -> Self {
        let workspace = root.join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let file = root.join("script.json");
        std::fs::write(&file, serde_json::to_vec(script).unwrap()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
        command
            .args(["--backend", "none", "--no-delegate", "--script"])
            .arg(&file)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(root.join("state"))
            .env("HOME", root)
            .env_remove("SPORE_STATE_DIR")
            .env_remove("XDG_DATA_HOME")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (name, value) in environment {
            command.env(name, value);
        }
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut server = Self {
            child,
            input,
            output,
            seen: Vec::new(),
        };
        server
            .send("init", "initialize", json!({"version": 1}))
            .await;
        server.response("init").await;
        server
    }

    async fn send(&mut self, id: &str, method: &str, params: Value) {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Read until a message matches. Other messages stay in `seen`.
    async fn until(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        if let Some(at) = self.seen.iter().position(&matches) {
            return self.seen.remove(at);
        }
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), self.output.next_line())
                .await
                .unwrap_or_else(|_| panic!("no answer; seen {:?}", self.seen))
                .unwrap()
                .expect("server stays open");
            let message: Value = serde_json::from_str(&line).unwrap();
            if matches(&message) {
                return message;
            }
            self.seen.push(message);
        }
    }

    async fn response(&mut self, id: &str) -> Value {
        self.until(|message| message["id"] == id).await
    }

    fn answered(&self, id: &str) -> bool {
        self.seen.iter().any(|message| message["id"] == id)
    }

    async fn stop(mut self) {
        self.send("stop", "shutdown", Value::Null).await;
        self.response("stop").await;
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("server exits")
            .unwrap();
        assert!(status.success());
    }
}

fn reply(text: &str) -> Value {
    json!([{"reply": {"text": text, "tool_calls": [], "stop_reason": "stop",
        "usage": {"input_tokens": 1, "output_tokens": 1}}}])
}

/// One stored account whose quota lookup goes to an HTTPS host.
fn account(root: &Path) -> String {
    credential_store(&root.join("state"))
        .add_account(
            Kind::OpenCodeGo.credential_id(),
            Credential::ApiKey {
                key: Secret::new("fixture-key"),
            },
            Some("fixture".into()),
        )
        .unwrap()
        .id
}

#[tokio::test]
async fn a_silent_quota_server_does_not_delay_a_turn_and_requests_share_one_lookup() {
    let root = tempfile::tempdir().unwrap();
    account(root.path());
    let (proxy, connections) = silent();
    let mut server =
        Server::start(root.path(), &reply("turn done"), &[("HTTPS_PROXY", &proxy)]).await;
    server.send("first", "usage", Value::Null).await;
    server.send("second", "usage", Value::Null).await;
    server.send("go", "prompt", json!({"text": "hello"})).await;
    server
        .until(|message| message["params"]["event"] == "turn_finished")
        .await;
    assert!(!server.answered("first") && !server.answered("second"));
    for id in ["first", "second"] {
        let response = server.response(id).await;
        let accounts = response["result"]["accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), 1, "{response}");
        assert!(accounts[0]["quota_error"].is_string(), "{response}");
    }
    assert_eq!(connections.lock().unwrap().len(), 1);
    server.stop().await;
}

#[tokio::test]
async fn an_account_removed_during_the_lookup_is_not_reported() {
    let root = tempfile::tempdir().unwrap();
    let id = account(root.path());
    let (proxy, _connections) = silent();
    let mut server = Server::start(root.path(), &reply("unused"), &[("HTTPS_PROXY", &proxy)]).await;
    server.send("usage", "usage", Value::Null).await;
    server
        .send(
            "logout",
            "logout_account",
            json!({"provider": Kind::OpenCodeGo.credential_id(), "account_id": id}),
        )
        .await;
    let removed = server.response("logout").await;
    assert!(removed["error"].is_null(), "{removed}");
    assert!(!server.answered("usage"));
    let response = server.response("usage").await;
    assert_eq!(response["result"]["accounts"], json!([]), "{response}");
    server.stop().await;
}

#[tokio::test]
async fn a_silent_login_server_leaves_the_loop_free_and_cancel_stops_the_start() {
    let root = tempfile::tempdir().unwrap();
    let (console, _connections) = silent();
    let mut server = Server::start(
        root.path(),
        &reply("turn done"),
        &[("SPORE_OPENCODE_CONSOLE_URL", &console)],
    )
    .await;
    server
        .send("login", "login", json!({"provider": "opencode-go"}))
        .await;
    server.send("state", "state", Value::Null).await;
    assert!(server.response("state").await["error"].is_null());
    assert!(!server.answered("login"));
    let started = Instant::now();
    server.send("cancel", "cancel", Value::Null).await;
    let cancelled = server.response("login").await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        cancelled["error"]["message"]
            .as_str()
            .unwrap()
            .contains("login cancelled"),
        "{cancelled}"
    );
    server.send("go", "prompt", json!({"text": "hello"})).await;
    server
        .until(|message| message["params"]["event"] == "turn_finished")
        .await;
    server.stop().await;
}

#[tokio::test]
async fn a_device_login_challenge_arrives_and_polling_stays_cancellable() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let console = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { return };
            let mut buffer = [0; 65536];
            let read = socket.read(&mut buffer).unwrap_or(0);
            let (status, body) = if buffer[..read].starts_with(b"POST /auth/device/code") {
                (
                    "200 OK",
                    r#"{"device_code":"fixture-device","user_code":"ABCD-EFGH","verification_uri_complete":"/device?user_code=ABCD-EFGH","expires_in":600,"interval":5}"#,
                )
            } else {
                ("400 Bad Request", r#"{"error":"authorization_pending"}"#)
            };
            let _ = socket.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    let mut server = Server::start(
        root.path(),
        &reply("unused"),
        &[("SPORE_OPENCODE_CONSOLE_URL", &console)],
    )
    .await;
    server
        .send("login", "login", json!({"provider": "opencode-go"}))
        .await;
    let challenge = server.response("login").await;
    assert_eq!(challenge["result"]["method"], "device", "{challenge}");
    assert_eq!(challenge["result"]["user_code"], "ABCD-EFGH");
    server.send("cancel", "login_cancel", Value::Null).await;
    assert_eq!(server.response("cancel").await["result"]["requested"], true);
    let failed = server
        .until(|message| message["params"]["status"] == "failed")
        .await;
    assert!(failed.to_string().contains("login"), "{failed}");
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_proxy_that_does_not_stop_leaves_the_loop_free() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let directory = auth_dir(&state).join("api-proxy");
    std::fs::create_dir_all(&directory).unwrap();
    for path in [&state, &auth_dir(&state), &directory] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Another process owns the proxy and never answers the stop request.
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("owner.lock"))
        .unwrap();
    owner.try_lock().unwrap();
    let _control = std::os::unix::net::UnixListener::bind(directory.join("control.sock")).unwrap();
    let mut server = Server::start(root.path(), &reply("unused"), &[]).await;
    server
        .send("disable", "api_proxy", json!({"action": "disable"}))
        .await;
    server.send("state", "state", Value::Null).await;
    assert!(server.response("state").await["error"].is_null());
    server
        .send("enable", "api_proxy", json!({"action": "enable"}))
        .await;
    assert_eq!(
        server.response("enable").await["error"]["message"],
        "the API proxy is stopping"
    );
    assert!(!server.answered("disable"));
    assert_eq!(
        server.response("disable").await["error"]["message"],
        "API proxy stop timed out"
    );
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_slow_git_probe_does_not_delay_a_turn() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, "#!/bin/sh\nPATH=/usr/bin:/bin\nsleep 2\nexit 1\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let mut server = Server::start(root.path(), &reply("turn done"), &[("PATH", &path)]).await;
    server.send("settings", "get_settings", Value::Null).await;
    server.send("go", "prompt", json!({"text": "hello"})).await;
    server
        .until(|message| message["params"]["event"] == "turn_finished")
        .await;
    assert!(!server.answered("settings"));
    let settings = server.response("settings").await;
    assert!(settings["result"]["entries"].is_array(), "{settings}");
    server.stop().await;
}
