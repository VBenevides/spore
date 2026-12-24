use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

const LAUNCH_FLAGS: [&str; 12] = [
    "--no-auto-resume",
    "--provider",
    "opencode-go",
    "--model",
    "deepseek-v4.1-flash",
    "--tools-profile",
    "minimal",
    "--no-delegate",
    "--act",
    "--no-adhd",
    "--backend",
    "none",
];

struct Fixture {
    root: tempfile::TempDir,
    work: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let work = work.canonicalize().unwrap();
        let state = private_directory(root.path(), "state");
        Self { root, work, state }
    }

    fn spawn(
        &self,
        flags: &[&str],
    ) -> (
        Child,
        ChildStdin,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
        command
            .arg("--workspace")
            .arg(&self.work)
            .arg("--state-dir")
            .arg(&self.state)
            .args(flags)
            .current_dir(&self.work)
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

async fn response(
    output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: &str,
) -> Value {
    loop {
        let frame = next(output).await;
        if frame.get("id") == Some(&Value::String(id.into())) {
            return frame;
        }
    }
}

async fn rpc(
    input: &mut ChildStdin,
    output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    let frame = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    input
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    response(output, id).await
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
    let state = response(&mut output, "init").await["result"]["state"].clone();
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\",\"params\":null}\n",
        )
        .await
        .unwrap();
    let shutdown = response(&mut output, "stop").await;
    assert!(shutdown.get("result").is_some(), "{shutdown}");
    drop(input);
    assert!(child.wait().await.unwrap().success());
    state
}

fn bare_tools() -> Vec<&'static str> {
    let mut tools = vec!["read", "search", "write", "edit", "bash", "jobs", "service"];
    tools.sort_unstable();
    tools
}

#[tokio::test]
async fn backend_settings_restart_in_place_preserve_history_and_persist_for_new_sessions() {
    use serde_json::json;
    for explicit_config in [false, true] {
        let fixture = Fixture::new();
        let path = fixture.root.path().join("explicit.yml");
        let mut config = spore_harness::config::Config {
            workspace: fixture.work.clone(),
            state_dir: fixture.state.clone(),
            backend: "none".into(),
            ..Default::default()
        };
        config.agent_backend.context = Some(spore_agent::native::Source::Pi);
        config.save_yaml(&path).unwrap();
        let script = fixture.root.path().join("script.json");
        std::fs::write(
            &script,
            serde_json::to_vec(&[spore_models::scripted::Step {
                reply: spore_models::Reply {
                    text: "saved reply".into(),
                    ..Default::default()
                },
                ..Default::default()
            }])
            .unwrap(),
        )
        .unwrap();
        let mut flags = LAUNCH_FLAGS.to_vec();
        flags.extend([
            "--provider",
            "commandcode",
            "--agent-backend",
            "spore-regular",
            "--system-prompt-source",
            "spore-slim",
            "--context-source",
            "spore-regular",
            "--transport-source",
            "spore-regular",
            "--pi-sdk",
            "/unused/sdk",
            "--script",
            script.to_str().unwrap(),
        ]);
        if explicit_config {
            flags.extend(["--config", path.to_str().unwrap()]);
        }
        let (mut child, mut input, mut output) = fixture.spawn(&flags);
        let initialized = rpc(
            &mut input,
            &mut output,
            "init",
            "initialize",
            json!({"version":1}),
        )
        .await;
        assert!(initialized.get("error").is_none(), "{initialized}");
        let session = initialized["result"]["state"]["session"].clone();
        rpc(
            &mut input,
            &mut output,
            "prompt",
            "prompt",
            json!({"text":"remember backend check"}),
        )
        .await;
        loop {
            let frame = next(&mut output).await;
            if frame["params"]["event"] == "turn_finished" {
                assert_eq!(frame["params"]["data"]["status"], "completed", "{frame}");
                break;
            }
        }
        let before = rpc(
            &mut input,
            &mut output,
            "state-before",
            "state",
            Value::Null,
        )
        .await;
        let history = before["result"]["messages"].clone();
        assert!(
            history.to_string().contains("remember backend check"),
            "{before}"
        );
        for (index, selected) in ["spore-slim", "spore-regular"].into_iter().enumerate() {
            let settings = rpc(
                &mut input,
                &mut output,
                &format!("settings-{index}"),
                "get_settings",
                Value::Null,
            )
            .await;
            let applied = rpc(&mut input, &mut output, &format!("apply-{index}"), "apply_settings", json!({"revision":settings["result"]["revision"],"changes":{"agent_backend":selected}})).await;
            assert!(applied.get("error").is_none(), "{applied}");
            let mut announced = false;
            loop {
                let frame = next(&mut output).await;
                if frame["params"]["event"] == "restarting" {
                    assert_eq!(frame["params"]["data"]["keys"], json!(["agent_backend"]));
                    announced = true;
                }
                if frame["params"]["event"] == "restarted" {
                    assert!(announced);
                    break;
                }
            }
            let state = rpc(
                &mut input,
                &mut output,
                &format!("reinit-{index}"),
                "initialize",
                json!({"version":1}),
            )
            .await;
            assert!(state.get("error").is_none(), "{state}");
            let state = &state["result"]["state"];
            assert_eq!(state["session"], session);
            assert_eq!(state["messages"], history);
            assert_eq!(state["agent_backend"]["preset"], selected);
            for part in spore_agent::native::PARTS {
                assert_eq!(state["agent_backend"][part], selected);
            }
            assert_eq!(state["isolation"]["backend"], "none");
            let mut fresh_flags = LAUNCH_FLAGS.to_vec();
            fresh_flags.extend(["--provider", "commandcode"]);
            let fresh = initialize(fixture.spawn(&fresh_flags)).await;
            assert_ne!(fresh["session"], session);
            assert_eq!(fresh["agent_backend"]["preset"], selected);
            for part in spore_agent::native::PARTS {
                assert_eq!(fresh["agent_backend"][part], selected);
            }
        }
        rpc(&mut input, &mut output, "stop", "shutdown", Value::Null).await;
        drop(input);
        assert!(
            tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
async fn exact_launch_flags_appear_in_the_initialize_snapshot() {
    let fixture = Fixture::new();
    let state = initialize(fixture.spawn(&LAUNCH_FLAGS)).await;

    assert_eq!(state["provider"], "opencode-go");
    assert_eq!(state["model"], "deepseek-v4.1-flash");
    assert_eq!(state["mode"], "act");
    assert_eq!(state["adhd"], false);
    assert_eq!(state["delegation"]["enabled"], false);
    assert_eq!(state["auto_resumed"], false);

    let mut tools = state["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool.as_str().unwrap())
        .collect::<Vec<_>>();
    tools.sort_unstable();
    assert_eq!(tools, bare_tools());

    assert_eq!(state["agent_backend"]["preset"], "spore-regular");
    for part in spore_agent::native::PARTS {
        assert_eq!(state["agent_backend"][part], "spore-regular");
    }
    assert_eq!(state["route_role"], "primary");
    assert_eq!(state["isolation"]["backend"], "none");
    assert_eq!(state["isolation"]["filesystem"], false);
    assert!(fixture.root.path().join("state").is_dir());
    let journal = std::fs::read_to_string(spore_harness::state::session_path(
        &fixture.state,
        state["session"].as_str().unwrap(),
    ))
    .unwrap();
    let records: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records[0]["entry"]["type"], "session");
    assert_eq!(
        records[0]["entry"]["workspace"],
        serde_json::json!(fixture.work)
    );
    assert_eq!(
        records[0]["entry"]["agent_backend"]["preset"],
        "spore-regular"
    );
}

#[tokio::test]
async fn agent_component_overrides_inherit_independently_of_cli_order() {
    for (preset, preset_first) in [
        ("spore-slim", true),
        ("spore-slim", false),
        ("pi-native", true),
        ("pi-native", false),
    ] {
        let fixture = Fixture::new();
        let mut flags = LAUNCH_FLAGS.to_vec();
        if preset_first {
            flags.extend(["--agent-backend", preset]);
        }
        for flag in [
            "--system-prompt-source",
            "--instructions-source",
            "--tools-source",
            "--tool-schemas-source",
            "--tool-output-source",
            "--agent-loop-source",
            "--context-source",
            "--transport-source",
        ] {
            flags.extend([flag, "spore-regular"]);
        }
        if !preset_first {
            flags.extend(["--agent-backend", preset]);
        }
        let state = initialize(fixture.spawn(&flags)).await;
        assert_eq!(state["agent_backend"]["preset"], "spore-slim");
        for part in spore_agent::native::PARTS {
            assert_eq!(state["agent_backend"][part], "spore-regular");
        }
        assert_eq!(state["isolation"]["backend"], "none");
        assert_eq!(state["provider"], "opencode-go");
        assert_eq!(state["model"], "deepseek-v4.1-flash");
        assert_eq!(state["delegation"]["enabled"], false);
    }
}

#[test]
fn unknown_component_sources_fail_explicitly() {
    for flags in [["--agent-backend", "typo"], ["--agent-loop-source", "typo"]] {
        let fixture = Fixture::new();
        let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
            .args(LAUNCH_FLAGS)
            .args(flags)
            .arg("--workspace")
            .arg(&fixture.work)
            .arg("--state-dir")
            .arg(&fixture.state)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("component source"), "{error}");
    }
}

#[tokio::test]
async fn rewrite_preset_and_legacy_alias_need_no_sdk_and_ignore_legacy_sdk_paths() {
    for (preset, sdk) in [
        ("spore-slim", None),
        ("spore-slim", Some("/definitely/not/an/installed/pi-sdk")),
        ("pi-native", None),
        ("pi-native", Some("/definitely/not/an/installed/pi-sdk")),
    ] {
        let fixture = Fixture::new();
        let mut flags = LAUNCH_FLAGS.to_vec();
        flags.extend(["--agent-backend", preset, "--provider", "commandcode"]);
        if let Some(path) = sdk {
            flags.extend(["--pi-sdk", path]);
        }
        let state = initialize(fixture.spawn(&flags)).await;
        assert_eq!(state["agent_backend"]["preset"], "spore-slim");
        for part in spore_agent::native::PARTS {
            assert_eq!(state["agent_backend"][part], "spore-slim");
        }
        assert_eq!(state["agent_backend"]["pi_version"], "1.10.0");
        assert_eq!(state["agent_backend"]["implementation"], "rust-pi-v1");
        assert_eq!(state["agent_backend"]["node_required"], false);
        assert_eq!(state["agent_backend"]["pi_sdk_ignored"], sdk.is_some());
        assert_eq!(
            state["agent_backend"]["pi_contract_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert_eq!(
            state["agent_backend"]["host_source_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert_eq!(state["isolation"]["backend"], "none");
        assert_eq!(state["model"], "deepseek-v4.1-flash");
        assert_eq!(state["tools"].as_array().unwrap().len(), 4);
    }
}

#[tokio::test]
async fn every_component_selector_accepts_rewrite_and_legacy_names() {
    for source in ["spore-slim", "pi-rewrite", "pi-native"] {
        let fixture = Fixture::new();
        let mut flags = LAUNCH_FLAGS.to_vec();
        flags.extend(["--provider", "commandcode"]);
        for flag in [
            "--system-prompt-source",
            "--instructions-source",
            "--tools-source",
            "--tool-schemas-source",
            "--tool-output-source",
            "--agent-loop-source",
            "--context-source",
            "--transport-source",
        ] {
            flags.extend([flag, source]);
        }
        let state = initialize(fixture.spawn(&flags)).await;
        assert_eq!(state["agent_backend"]["preset"], "spore-regular");
        for part in spore_agent::native::PARTS {
            assert_eq!(state["agent_backend"][part], "spore-slim");
        }
        assert_eq!(state["agent_backend"]["node_required"], false);
        assert_eq!(state["tools"].as_array().unwrap().len(), 4);
    }
}

async fn permission_state(mode: &str) -> Value {
    let fixture = Fixture::new();
    let mut flags = LAUNCH_FLAGS.to_vec();
    flags.extend(["--permission-mode", mode]);
    initialize(fixture.spawn(&flags)).await
}

#[tokio::test]
async fn strict_permission_mode_no_longer_overrides_the_capability_mode() {
    let state = permission_state("strict").await;
    assert_eq!(state["mode"], "act");
    assert_eq!(state["permission_mode"], "strict");
    assert_eq!(state["approval_policy"], "strict");
    assert_eq!(state["delegation"]["enabled"], false);
    assert_eq!(state["auto_resumed"], false);
}

#[tokio::test]
async fn guarded_permission_mode_initializes_act() {
    let state = permission_state("guarded").await;
    assert_eq!(state["mode"], "act");
    assert_eq!(state["permission_mode"], "guarded");
    assert_eq!(state["approval_policy"], "lax");
    assert_eq!(state["delegation"]["enabled"], false);
}

#[tokio::test]
async fn permissive_permission_mode_initializes_act() {
    let state = permission_state("permissive").await;
    assert_eq!(state["mode"], "act");
    assert_eq!(state["permission_mode"], "permissive");
    assert_eq!(state["approval_policy"], "off");
}

#[tokio::test]
async fn yolo_permission_mode_initializes_act() {
    let state = permission_state("yolo").await;
    assert_eq!(state["mode"], "act");
    assert_eq!(state["permission_mode"], "yolo");
    assert_eq!(state["approval_policy"], "off");
}

async fn approval_state(policy: &str) -> Value {
    let fixture = Fixture::new();
    let mut flags = LAUNCH_FLAGS.to_vec();
    flags.extend(["--approval-policy", policy]);
    initialize(fixture.spawn(&flags)).await
}

#[tokio::test]
async fn the_approval_policy_flag_selects_the_session_policy() {
    assert_eq!(approval_state("strict").await["approval_policy"], "strict");
    assert_eq!(approval_state("off").await["approval_policy"], "off");
}

#[tokio::test]
async fn the_approval_policy_flag_wins_over_the_legacy_preset() {
    let fixture = Fixture::new();
    let mut flags = LAUNCH_FLAGS.to_vec();
    flags.extend(["--permission-mode", "yolo", "--approval-policy", "strict"]);
    let state = initialize(fixture.spawn(&flags)).await;
    assert_eq!(state["approval_policy"], "strict");
}

#[test]
fn invalid_approval_policy_uses_the_fixed_error() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = private_directory(root.path(), "state");
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .args([
            "--approval-policy",
            "guarded",
            "--workspace",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("approval policy must be off, lax, or strict"),
        "{text}"
    );
}

#[test]
fn invalid_permission_mode_uses_the_fixed_error() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = private_directory(root.path(), "state");
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .args([
            "--permission-mode",
            "unsafe",
            "--workspace",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("permission mode must be strict, guarded, permissive, or yolo"),
        "{text}"
    );
}

#[test]
fn help_lists_launch_flags() {
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .arg("--help")
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    for option in [
        "--agent-backend spore-regular|spore-slim",
        "--backend bubblewrap|none|docker|podman",
        "--system-prompt-source spore-regular|spore-slim",
        "--instructions-source spore-regular|spore-slim",
        "--tools-source spore-regular|spore-slim",
        "--tool-schemas-source spore-regular|spore-slim",
        "--tool-output-source spore-regular|spore-slim",
        "--agent-loop-source spore-regular|spore-slim",
        "--context-source spore-regular|spore-slim",
        "--transport-source spore-regular|spore-slim",
        "--clean-env",
        "--sandbox-ssh-agent|--no-sandbox-ssh-agent",
    ] {
        assert!(text.contains(option), "{option} missing from help:\n{text}");
    }
    assert!(text.contains("read, search, write, edit, bash, jobs, service"));
    assert!(text.contains("--tools-profile default|minimal"), "{text}");
    assert!(
        text.contains("--permission-mode strict|guarded|permissive|yolo"),
        "{text}"
    );
    assert!(text.contains("--approval-policy off|lax|strict"), "{text}");
    assert!(text.contains("--adhd|--no-adhd"), "{text}");
    assert!(
        text.contains("--thinking-level none|minimal|low|medium|high|xhigh|max"),
        "{text}"
    );
}

#[tokio::test]
async fn thinking_level_max_and_none_appear_in_the_initialize_snapshot() {
    let fixture = Fixture::new();
    let state = initialize(fixture.spawn(&[
        "--model",
        "gpt-6-luna",
        "--thinking-level",
        "max",
        "--backend",
        "none",
        "--no-delegate",
    ]))
    .await;
    assert_eq!(state["provider"], Value::Null);
    assert_eq!(state["reasoning_effort"], "max");

    let fixture = Fixture::new();
    let state = initialize(fixture.spawn(&[
        "--model",
        "gpt-6-luna",
        "--thinking-level",
        "none",
        "--backend",
        "none",
        "--no-delegate",
    ]))
    .await;
    assert_eq!(state["reasoning_effort"], "none");
}

#[test]
fn version_flag_prints_the_server_version() {
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("spore-server "), "{stdout}");
    assert!(stdout.contains(env!("CARGO_PKG_VERSION")), "{stdout}");
}

#[test]
fn invalid_thinking_level_uses_the_fixed_error() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = private_directory(root.path(), "state");
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .args([
            "--thinking-level",
            "ultra",
            "--workspace",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("thinking level must be none, minimal, low, medium, high, xhigh, or max"),
        "{text}"
    );
}

#[test]
fn invalid_tools_profile_uses_the_fixed_error() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = private_directory(root.path(), "state");
    let output = StdCommand::new(env!("CARGO_BIN_EXE_spore-server"))
        .args([
            "--tools-profile",
            "custom",
            "--workspace",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("tools profile must be default or minimal"),
        "{text}"
    );
}
