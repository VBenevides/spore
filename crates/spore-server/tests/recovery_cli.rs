use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use spore_models::{Message, Reply, ToolCall};
use std::process::Command;

#[test]
fn cli_inspects_and_records_explicit_reconciliation_without_loading_a_provider() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"message","message":Message::user("work")}))
        .unwrap();
    let reply = Reply {
        text: "working".into(),
        tool_calls: vec![ToolCall {
            id: "one".into(),
            name: "write".into(),
            arguments: json!({"path":"must-not-exist","content":"sensitive fixture content"}),
        }],
        ..Default::default()
    };
    session
        .append(json!({"type":"message","message":Message::assistant(&reply)}))
        .unwrap();
    session.append(json!({"type":"tool_intent","id":"one","name":"write","arguments":{"path":"must-not-exist","content":"sensitive fixture content"}})).unwrap();
    let before = std::fs::read(&path).unwrap();
    drop(session);
    let output = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .args(["inspect", "session", "--state-dir"])
        .arg(root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report[0]["tool_id"], "one");
    assert_eq!(report[0]["prompt_id"], 2);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("sensitive fixture content"));
    let evidence = root.path().join("evidence.txt");
    std::fs::write(
        &evidence,
        "Workspace inspection confirmed no effect was produced",
    )
    .unwrap();
    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_spore-server"))
            .args(["reconcile", "session", "--state-dir"])
            .arg(root.path())
            .args([
                "--prompt-id",
                "2",
                "--tool-call",
                "one",
                "--decision",
                "not-run",
                "--evidence",
            ])
            .arg(&evidence)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("No tool was replayed"));
    }
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
    let session = Session::open(&path).unwrap();
    assert_eq!(session.records().len(), 5);
    assert_eq!(session.history().unwrap().len(), 3);
    assert!(!root.path().join("must-not-exist").exists());
}

#[test]
fn cli_refuses_missing_sessions_and_incomplete_decisions() {
    let root = tempfile::tempdir().unwrap();
    for action in ["inspect", "reconcile"] {
        let output = Command::new(env!("CARGO_BIN_EXE_spore-server"))
            .args([action, "missing", "--state-dir"])
            .arg(root.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!root.path().join("missing.jsonl").exists());
    }
}
