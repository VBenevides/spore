use std::path::{Path, PathBuf};
use std::process::Command;

fn state_dir() -> PathBuf {
    let root = tempfile::tempdir().unwrap().keep();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn goal(state: &Path, args: &[&str]) -> (bool, serde_json::Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .arg("goal")
        .args(args)
        .arg("--session")
        .arg("fixture-session")
        .arg("--state-dir")
        .arg(state)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (output.status.success(), value)
}

#[test]
fn the_goal_command_persists_status_and_requires_an_output() {
    let state = state_dir();
    let (ok, started) = goal(&state, &["start", "ship the handover"]);
    assert!(ok, "{started}");
    assert_eq!(started["status"], "active");
    let (ok, status) = goal(&state, &["status"]);
    assert!(ok);
    assert_eq!(status["objective"], "ship the handover");
    // A second open goal is refused instead of replacing the first.
    let (ok, error) = goal(&state, &["start", "second"]);
    assert!(!ok);
    assert_eq!(error, serde_json::Value::Null);
    let (ok, completed) = goal(&state, &["complete", "docs/goals.md"]);
    assert!(ok, "{completed}");
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["outputs"][0], "docs/goals.md");
    // Duplicate completion is refused.
    let (ok, _) = goal(&state, &["complete", "again"]);
    assert!(!ok);
    let (ok, stopped) = goal(&state, &["start", "third", "--tokens", "2000"]);
    assert!(ok, "{stopped}");
    assert_eq!(stopped["budget"]["max_tokens"], 2000);
    assert!(stopped["budget"].get("max_turns").is_none());
    assert!(stopped["budget"].get("max_seconds").is_none());
    let (ok, stopped) = goal(&state, &["stop", "operator stopped the goal"]);
    assert!(ok, "{stopped}");
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(stopped["stop_reason"], "operator stopped the goal");
    let (ok, resumed) = goal(&state, &["resume"]);
    assert!(ok, "{resumed}");
    assert_eq!(resumed["status"], "active");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(state.join("goals").join("fixture-session.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    assert!(
        std::fs::read_to_string(state.join("goals").join("fixture-session.json"))
            .unwrap()
            .contains("goal-")
    );
}
