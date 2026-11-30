use std::process::Command;

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME");
    command
}

#[test]
fn help_lists_profiles_and_explains_precedence() {
    let output = server().arg("--help").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("--profile default|minimal|review|benchmark|yolo"),
        "{text}"
    );
    assert!(text.contains("explicit flags win over it"), "{text}");
    assert!(text.contains("never changes the sandbox backend"), "{text}");
}

#[test]
fn invalid_profiles_fail_with_the_fixed_error() {
    let output = server()
        .args(["--profile", "bogus", "--help"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "--help must short-circuit profile validation"
    );

    let output = server().args(["--profile", "bogus"]).output().unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("profile must be default, minimal, review, benchmark, or yolo"),
        "{text}"
    );
}

#[test]
fn yolo_with_an_explicit_unisolated_backend_fails_validation() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let state = root.path().join("state");
    let output = server()
        .arg("--profile")
        .arg("yolo")
        .arg("--backend")
        .arg("none")
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("delegation requires an isolated execution backend"),
        "{text}"
    );
}
