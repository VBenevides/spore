use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

struct Fixture {
    root: tempfile::TempDir,
    work: PathBuf,
    other: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let work = work.canonicalize().unwrap();
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let other = other.canonicalize().unwrap();
        let state = private_directory(root.path(), "state");
        let sessions = private_directory(&state, "sessions");
        let path = sessions.join("saved.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        session
            .append(json!({"type":"session","workspace":work,"page_context_version":1}))
            .unwrap();
        session
            .append(json!({"type":"message","message":{"role":"user","text":"saved prompt"}}))
            .unwrap();
        drop(session);
        Self {
            root,
            work,
            other,
            state,
        }
    }

    fn spawn(
        &self,
        flags: &[&str],
    ) -> (
        Child,
        ChildStdin,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) {
        self.spawn_from(&self.work, Some(&self.work), flags)
    }

    fn spawn_from(
        &self,
        cwd: &Path,
        workspace: Option<&Path>,
        flags: &[&str],
    ) -> (
        Child,
        ChildStdin,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
        command.args(["--backend", "none", "--no-delegate"]);
        if let Some(workspace) = workspace {
            command.arg("--workspace").arg(workspace);
        }
        command
            .arg("--state-dir")
            .arg(&self.state)
            .args(flags)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        (child, input, output)
    }
}

fn private_directory(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

async fn next(output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(5), output.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn startup_state(fixture: &Fixture, flags: &[&str]) -> Value {
    initialize(fixture.spawn(flags)).await
}

async fn initialize(
    (mut child, mut input, mut output): (
        Child,
        ChildStdin,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ),
) -> Value {
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n",
        )
        .await
        .unwrap();
    let state = loop {
        let message = next(&mut output).await;
        if message.get("id") == Some(&json!("init")) {
            break message["result"]["state"].clone();
        }
    };
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\",\"params\":null}\n",
        )
        .await
        .unwrap();
    let response = loop {
        let message = next(&mut output).await;
        if message.get("id") == Some(&json!("stop")) {
            break message;
        }
    };
    assert!(response.get("result").is_some(), "{response}");
    drop(input);
    assert!(child.wait().await.unwrap().success());
    state
}

#[tokio::test]
async fn server_startup_marks_auto_resume_and_no_auto_resume_starts_fresh() {
    let fixture = Fixture::new();
    let resumed = startup_state(&fixture, &["--auto-resume"]).await;
    assert_eq!(resumed["session"], "saved");
    assert_eq!(resumed["auto_resumed"], true);

    let fresh = startup_state(&fixture, &["--no-auto-resume"]).await;
    assert_ne!(fresh["session"], "saved");
    assert_eq!(fresh["auto_resumed"], false);
    assert!(fixture.root.path().join("state").is_dir());
}

#[tokio::test]
async fn state_config_workspace_does_not_pin_the_launch_directory() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.state.join("config.yml"),
        format!(
            "workspace: {}\nbackend: none\ndelegation_enabled: false\n",
            fixture.work.display()
        ),
    )
    .unwrap();

    let state = initialize(fixture.spawn_from(&fixture.other, None, &["--auto-resume"])).await;

    assert_eq!(state["workspace"], fixture.other.display().to_string());
    assert_eq!(state["auto_resumed"], false);
    assert_ne!(state["session"], "saved");
}
