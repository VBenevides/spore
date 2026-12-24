use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

const DELAY: Duration = Duration::from_millis(400);

/// A model list endpoint that fails late.
fn slow_models() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { return };
            let _ = socket.read(&mut [0; 65536]);
            std::thread::sleep(DELAY);
            let body = r#"{"data":[{"id":"local-model"}]}"#;
            let _ = socket.write_all(
                format!(
                    "HTTP/1.1 500 Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}

/// Run one server that lists models once and return its stderr.
async fn stderr_of(root: &Path, timing: Option<&str>) -> String {
    let workspace = root.join("private-workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = root.join("config.yml");
    std::fs::write(
        &config,
        format!(
            "provider: openai-compatible\nmodel: local-model\nendpoint: {}\n",
            slow_models()
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .args(["--backend", "none", "--no-delegate"])
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(root.join("state"))
        .env("HOME", root)
        .env_remove("SPORE_UI_TIMING")
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(value) = timing {
        command.env("SPORE_UI_TIMING", value);
    }
    let mut child = command.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    for (id, method, params) in [
        ("init", "initialize", json!({"version": 1})),
        ("models", "list_models", Value::Null),
        ("stop", "shutdown", Value::Null),
    ] {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), output.next_line())
                .await
                .expect("server answers")
                .unwrap()
                .expect("server stays open");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id") == Some(&json!(id)) {
                assert!(message.get("error").is_none(), "{message}");
                break;
            }
        }
    }
    drop(input);
    let mut errors = String::new();
    let mut stderr = child.stderr.take().unwrap();
    tokio::time::timeout(Duration::from_secs(10), stderr.read_to_string(&mut errors))
        .await
        .expect("server exits after shutdown")
        .unwrap();
    assert!(child.wait().await.unwrap().success(), "{errors}");
    errors
}

#[tokio::test]
async fn no_counter_output_when_profiling_is_off() {
    let root = tempfile::tempdir().unwrap();
    for value in [None, Some("0")] {
        let errors = stderr_of(root.path(), value).await;
        assert!(!errors.contains("server timing:"), "{errors}");
    }
}

#[tokio::test]
async fn the_report_holds_named_numbers_only() {
    let root = tempfile::tempdir().unwrap();
    let errors = stderr_of(root.path(), Some("1")).await;
    let report = errors
        .lines()
        .find_map(|line| line.strip_prefix("server timing: "))
        .unwrap_or_else(|| panic!("no report: {errors}"));
    let fields: Vec<(&str, f64)> = report
        .split(' ')
        .map(|field| {
            let (name, value) = field.split_once('=').unwrap();
            (name, value.parse().unwrap())
        })
        .collect();
    let names: Vec<&str> = fields.iter().map(|field| field.0).collect();
    assert_eq!(
        names,
        [
            "loop_longest_ms",
            "secret_scans",
            "secret_scan_total_ms",
            "secret_scan_longest_ms",
            "content_cache_hits"
        ]
    );
}

#[tokio::test]
async fn a_repeated_search_is_counted_as_a_cache_hit() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("private-workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("notes.txt"), "needle\n").unwrap();
    let search = |id: &str| spore_models::scripted::Step {
        reply: spore_models::Reply {
            tool_calls: vec![spore_models::ToolCall {
                id: id.into(),
                name: "search".into(),
                arguments: json!({"path":".","query":"needle"}),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let done = spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "done".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&[search("one"), search("two"), done]).unwrap(),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .args(["--backend", "none", "--no-delegate", "--script"])
        .arg(&script)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(root.path().join("state"))
        .env("HOME", root.path())
        .env("SPORE_UI_TIMING", "1")
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    for (id, method, params) in [
        ("init", "initialize", json!({"version": 1})),
        ("go", "prompt", json!({"text": "find it"})),
    ] {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
    }
    loop {
        let line = tokio::time::timeout(Duration::from_secs(20), output.next_line())
            .await
            .expect("turn finishes")
            .unwrap()
            .expect("server stays open");
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["params"]["event"] == "turn_finished" {
            break;
        }
    }
    drop(input);
    let result = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("server exits")
        .unwrap();
    let errors = String::from_utf8_lossy(&result.stderr);
    let report = errors
        .lines()
        .find(|line| line.starts_with("server timing: "))
        .unwrap_or_else(|| panic!("no report: {errors}"));
    let hits: u64 = report
        .rsplit_once("content_cache_hits=")
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert!(hits >= 1, "{report}");
    assert!(
        !report.contains("needle") && !report.contains("notes"),
        "{report}"
    );
}
