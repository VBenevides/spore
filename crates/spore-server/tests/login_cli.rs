use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let state = root.path().join("state");
    (root, workspace, state)
}

fn server(home: &Path, workspace: &Path, state: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .args(args)
        .arg("--workspace")
        .arg(workspace)
        .arg("--state-dir")
        .arg(state)
        .env("HOME", home)
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME");
    command
}

#[test]
fn help_documents_opencode_go_device_login_and_key_path() {
    let output = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("login opencode-go"), "{text}");
    assert!(text.contains("device-code OAuth"), "{text}");
    assert!(text.contains("key opencode-go"), "{text}");
}

#[test]
fn opencode_go_login_rejects_unsupported_methods_without_network() {
    let (root, workspace, state) = fixture();
    let output = server(
        root.path(),
        &workspace,
        &state,
        &["login", "opencode-go", "--method", "api-key"],
    )
    .output()
    .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("unsupported login method api-key"), "{text}");
    assert!(text.contains("key opencode-go"), "{text}");
}

#[test]
fn key_and_logout_opencode_go_remain_offline_api_key_paths() {
    let (root, workspace, state) = fixture();
    let mut child = server(root.path(), &workspace, &state, &["key", "opencode-go"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"fixture-api-key\n")
        .unwrap();
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    assert!(String::from_utf8_lossy(&stderr).contains("API key saved as"));
    assert!(!String::from_utf8_lossy(&stdout).contains("fixture-api-key"));

    let output = server(root.path(), &workspace, &state, &["logout", "opencode-go"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Credentials removed for opencode-go.")
    );
}
