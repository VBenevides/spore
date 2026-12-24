use serde_json::json;
use spore_agent::Tool;
use spore_harness::{
    config::Config,
    jobs::{self, JobTool, Manager, ServiceTool},
};
use spore_policy::{
    ExecutionEnvironment, ExecutionError, ExecutionProfile, Mode, ToolPolicy, select_backend,
};
use spore_protocol::{JobKind, JobStatus};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

async fn setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<dyn ExecutionEnvironment>,
) {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: work.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    (work, state, environment)
}

#[tokio::test]
async fn duplicate_starts_are_idempotent_and_outcomes_survive_restart() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    let handle = manager.handle();
    let command = "printf x >> count; printf 'café'; sleep .05";
    let (one, two) = tokio::join!(
        handle.start("session-one", "check", command, 1000),
        handle.start("session-one", "check", command, 1000)
    );
    assert_eq!(one.unwrap().id, two.unwrap().id);
    assert!(
        handle
            .start("session-one", "check", "touch unexpected", 1000)
            .await
            .is_err()
    );
    let completed = handle
        .wait("session-one", "check", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(completed.status, JobStatus::Succeeded);
    assert_eq!(completed.sequence, 1);
    let output = handle.output("session-one", "check").await.unwrap();
    assert_eq!(output["output"]["stdout"], "café");
    assert_eq!(
        handle
            .start("session-one", "check", command, 1000)
            .await
            .unwrap()
            .sequence,
        1
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("count")).unwrap(),
        "x"
    );
    manager.shutdown().await.unwrap();
    drop(manager);
    drop(handle);
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    assert_eq!(
        manager
            .handle()
            .start("session-one", "check", command, 1000)
            .await
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("count")).unwrap(),
        "x"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn retired_intent_metadata_does_not_prevent_session_startup() {
    let (_work, state, env) = setup().await;
    let mut record = recent_job("session", "legacy", now(), now());
    record["intent"] = json!({
        "objective": "legacy background check",
        "workspace": "/old/workspace",
        "owner_turn": "old-turn",
        "objective_revision": 1,
        "authorization": {"retired": true},
        "next_step": "retired continuation",
        "artifacts": ["old.log"]
    });
    record["delivery"] = json!("acknowledged");
    private_file(&state.path().join("jobs/session/legacy.json"), &record);

    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let listed = manager.handle().list("session").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "legacy");
    assert_eq!(listed[0].status, JobStatus::Succeeded);
    assert_eq!(jobs::list(state.path(), Some("session")).unwrap().len(), 1);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn job_timeout_ceiling_supports_a_twenty_four_hour_lifetime() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let started = handle
        .start("session", "long", "true", 86_400_000)
        .await
        .unwrap();
    assert_eq!(started.status, JobStatus::Running);
    assert_eq!(
        handle
            .wait("session", "long", 3000, CancellationToken::new())
            .await
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    assert!(
        handle
            .start("session", "too-long", "true", 86_400_001)
            .await
            .is_err()
    );
    assert!(handle.start("session", "zero", "true", 0).await.is_err());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn wait_accepts_one_hour_and_returns_promptly_on_completion() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session", "soon", "sleep 0.05", 1000)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let completed = handle
        .wait(
            "session",
            "soon",
            jobs::MAX_JOB_WAIT_MS,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(completed.status, JobStatus::Succeeded);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "wait should return on the completion event, not the deadline"
    );
    let too_long = handle
        .wait(
            "session",
            "soon",
            jobs::MAX_JOB_WAIT_MS + 1,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        too_long.contains("job wait must be at most 3600000 milliseconds"),
        "{too_long}"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_start_returns_completed_success_and_failure_output() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let tool = JobTool::new(handle.clone(), ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
    for (id, command, status, exit_code) in [
        (
            "success",
            "printf 'café'; printf diagnostic >&2",
            "succeeded",
            0,
        ),
        (
            "failure",
            "printf 'café'; printf diagnostic >&2; exit 7",
            "failed",
            7,
        ),
    ] {
        let response = tool
            .execute(
                json!({"action":"start","id":id,"command":command,"timeout_ms":1000}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(result["session_id"], "session");
        assert_eq!(result["id"], id);
        assert_eq!(result["status"], status);
        assert!(result["sequence"].as_u64().unwrap() >= 1);
        assert_eq!(result["exit_code"], exit_code);
        assert_eq!(result["truncated"], false);
        assert_eq!(result["output"]["stdout"], "café");
        assert_eq!(result["output"]["stderr"], "diagnostic");
        assert_eq!(result["output"]["exit_code"], exit_code);
        assert_eq!(result["output"]["truncated"], false);
        assert!(result["error"].is_null());
    }
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_start_blocks_while_the_job_runs_and_returns_bounded_output() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let tool = JobTool::new(handle.clone(), ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
    assert!(
        tool.execute(
            json!({"action":"start","session":"other","id":"x","command":"true"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .is_err(),
        "a start for another session is refused"
    );
    let blocking = tokio::spawn({
        let handle = handle.clone();
        let env = env.clone();
        async move {
            let tool = JobTool::new(handle, ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
            tool.execute(
                json!({"action":"start","id":"bounded","command":"while [ ! -f release ]; do sleep .01; done; printf 'HEAD-MARK\\n'; head -c 200000 /dev/zero | tr '\\0' x; printf '\\nTAIL-MARK-END\\n'","timeout_ms":10000}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        handle.status("session", "bounded").await.unwrap().status,
        JobStatus::Running,
        "start is still blocked while the job runs"
    );
    std::fs::write(work.path().join("release"), "").unwrap();
    let response = blocking.await.unwrap().unwrap();
    let completed: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(completed["status"], "succeeded");
    assert_eq!(completed["truncated"], true);
    assert_eq!(completed["output"]["truncated"], true);
    let stdout = completed["output"]["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("HEAD-MARK\n"));
    assert!(stdout.ends_with("TAIL-MARK-END\n"));
    assert!(stdout.contains("[output truncated:"));
    assert!(stdout.len() <= 32_768 + 128);
    assert!(!response.contains("Full output:"));
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn timeouts_failures_and_bounded_output_remain_readable() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session", "timeout", "printf before; sleep 10", 100)
        .await
        .unwrap();
    let result = handle
        .wait("session", "timeout", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.status, JobStatus::TimedOut);
    let output = handle.output("session", "timeout").await.unwrap();
    assert_eq!(output["output"]["stdout"], "before");
    assert!(
        output["output"]["stderr"]
            .as_str()
            .unwrap()
            .contains("deadline")
    );
    handle
        .start("session", "failure", "printf failure; exit 7", 1000)
        .await
        .unwrap();
    assert_eq!(
        handle
            .wait("session", "failure", 3000, CancellationToken::new())
            .await
            .unwrap()
            .exit_code,
        Some(7)
    );
    handle
        .start(
            "session",
            "large",
            "printf 'HEAD-MARK\\n'; head -c 200000 /dev/zero | tr '\\0' x; printf '\\nTAIL-MARK-END\\n'",
            1000,
        )
        .await
        .unwrap();
    assert!(
        handle
            .wait("session", "large", 3000, CancellationToken::new())
            .await
            .unwrap()
            .truncated
    );
    let output = handle.output("session", "large").await.unwrap();
    let stdout = output["output"]["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("HEAD-MARK\n"), "{stdout:?}");
    assert!(stdout.ends_with("TAIL-MARK-END\n"), "{stdout:?}");
    assert!(stdout.contains("[output truncated:"), "{stdout:?}");
    assert!(
        stdout.len() <= 32_768 + 128,
        "visible output exceeded its budget: {stdout:?}"
    );
    assert!(!output.to_string().contains("Full output:"));
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn waits_cancel_independently_and_session_switch_stops_old_jobs() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "old", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("old", "long", "sleep 10; touch late", 20000)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(handle.wait("old", "long", 3000, cancel).await.is_err());
    assert_eq!(
        handle.status("old", "long").await.unwrap().status,
        JobStatus::Running
    );
    manager.select("new").await.unwrap();
    assert!(handle.output("old", "long").await.is_err());
    assert!(handle.list("new").await.unwrap().is_empty());
    manager.select("old").await.unwrap();
    assert_eq!(
        handle.status("old", "long").await.unwrap().status,
        JobStatus::Cancelled
    );
    assert!(!work.path().join("late").exists());
    assert_eq!(
        handle.cancel("old", "long").await.unwrap().status,
        JobStatus::Cancelled
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_running_stops_every_running_job() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    for id in ["one", "two"] {
        let command = format!("sleep 10; touch {id}");
        handle.start("session", id, &command, 20_000).await.unwrap();
    }
    handle.cancel_running().await.unwrap();
    for id in ["one", "two"] {
        assert_eq!(
            handle.status("session", id).await.unwrap().status,
            JobStatus::Cancelled
        );
        assert!(!work.path().join(id).exists(), "{id} must not run");
    }
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn resource_and_identity_limits_reject_extra_effects() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    for index in 0..10 {
        handle
            .start("session", &format!("job-{index}"), "sleep 10", 20000)
            .await
            .unwrap();
    }
    let limit = handle
        .start("session", "eleven", "touch unexpected", 1000)
        .await
        .unwrap_err()
        .to_string();
    assert!(limit.contains("at most 10 jobs"), "{limit}");
    assert!(
        handle
            .start("other", "job", "touch unexpected", 1000)
            .await
            .is_err()
    );
    assert!(
        handle
            .start("session", "../escape", "true", 1000)
            .await
            .is_err()
    );
    assert!(
        handle
            .start("session", "job", "true", 86_400_001)
            .await
            .is_err()
    );
    assert!(
        handle
            .wait(
                "session",
                "one",
                jobs::MAX_JOB_WAIT_MS + 1,
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(Manager::open(state.path().into(), "session", env.clone()).is_err());
    assert!(!work.path().join("unexpected").exists());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn incomplete_records_are_interrupted_without_replay() {
    use std::os::unix::fs::PermissionsExt;
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    manager.shutdown().await.unwrap();
    drop(manager);
    let path = state.path().join("jobs/session/pending.json");
    std::fs::write(&path, json!({"session_id":"session","id":"pending","command":"touch replayed","timeout_ms":1000,"status":"running","sequence":0,"output":null,"error":null}).to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let result = manager
        .handle()
        .start("session", "pending", "touch replayed", 1000)
        .await
        .unwrap();
    assert_eq!(result.status, JobStatus::Interrupted);
    assert!(!work.path().join("replayed").exists());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn storage_failure_never_reports_a_successful_durable_outcome() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start(
            "session",
            "check",
            "while [ ! -e release ]; do sleep .01; done; printf done",
            1000,
        )
        .await
        .unwrap();
    let path = state.path().join("jobs/session");
    let hidden = state.path().join("jobs/hidden");
    std::fs::rename(&path, &hidden).unwrap();
    std::fs::write(work.path().join("release"), "").unwrap();
    assert!(
        handle
            .wait("session", "check", 3000, CancellationToken::new())
            .await
            .is_err()
    );
    assert!(handle.list("session").await.is_err());
    assert!(
        handle
            .start("session", "another", "true", 1000)
            .await
            .is_err()
    );
    assert!(manager.shutdown().await.is_err());
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(hidden.join("check.json")).unwrap()).unwrap();
    assert_eq!(record["status"], "running");
    std::fs::rename(hidden, path).unwrap();
    drop(handle);
    drop(manager);
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    assert_eq!(
        manager
            .handle()
            .status("session", "check")
            .await
            .unwrap()
            .status,
        JobStatus::Interrupted
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn job_tool_requires_enabled_shell_execution_and_closed_arguments() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let arguments =
        json!({"action":"start","session":"session","id":"one","command":"touch effect"});
    for policy in [
        ToolPolicy::new(Mode::Ask, ["jobs", "bash"]),
        ToolPolicy::new(Mode::Act, ["jobs"]),
    ] {
        let tool = JobTool::new(manager.handle(), policy);
        assert!(!tool.read_only());
        assert!(
            tool.execute(arguments.clone(), env.as_ref(), CancellationToken::new())
                .await
                .is_err()
        );
    }
    let tool = JobTool::new(
        manager.handle(),
        ToolPolicy::new(Mode::Act, ["jobs", "bash"]),
    );
    let definition = tool.definition();
    assert!(definition.description.contains("start requires id/command"));
    assert_eq!(definition.parameters["required"], json!(["action"]));
    assert!(serde_json::to_string(&definition).unwrap().len() <= 900);
    assert!(!definition.description.contains("session session"));
    assert_eq!(
        definition.parameters["properties"]["timeout_ms"]["maximum"],
        json!(86_400_000)
    );
    assert_eq!(
        definition.parameters["properties"]["timeout_ms"]["default"],
        json!(600_000)
    );
    assert!(
        definition.parameters["properties"]["wait_ms"].is_null(),
        "the wait field is gone"
    );
    assert!(
        !definition.parameters["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "wait"),
        "the wait action is gone"
    );
    let bad_action = tool
        .execute(
            json!({"action":"status","id":"one","command":"unexpected"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        bad_action.contains("jobs status does not accept command"),
        "{bad_action}"
    );
    assert!(
        bad_action.contains("accepted fields: action, id"),
        "{bad_action}"
    );
    let missing_command = tool
        .execute(
            json!({"action":"start","id":"one"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        missing_command.contains("jobs start requires a non-empty command"),
        "{missing_command}"
    );
    let unknown_objective = tool
        .execute(
            json!({"action":"start","id":"one","command":"true","objective":"work"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        unknown_objective.contains("unknown field `objective`"),
        "{unknown_objective}"
    );
    let wrong_session = tool
        .execute(
            json!({"action":"status","session":"other","id":"one"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        wrong_session.contains("binds the active session automatically"),
        "{wrong_session}"
    );
    let removed_wait = tool
        .execute(
            json!({"action":"wait","id":"one"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        removed_wait.contains("jobs start now returns the terminal result"),
        "{removed_wait}"
    );
    let missing = tool
        .execute(
            json!({"action":"status","id":"missing"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        missing.contains("job missing does not exist in session session"),
        "{missing}"
    );
    let mut malformed = arguments.clone();
    malformed["approve"] = json!(true);
    assert!(
        tool.execute(malformed, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    assert!(!work.path().join("effect").exists());
    let output = tool
        .execute(arguments, env.as_ref(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap()["id"],
        "one"
    );
    assert_eq!(
        manager
            .handle()
            .wait("session", "one", 3000, CancellationToken::new())
            .await
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    let config = Config {
        tools: vec!["jobs".into()],
        ..Default::default()
    };
    assert!(config.validate().is_err());
    assert!(Config::default().tools.iter().any(|tool| tool == "jobs"));
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[test]
fn minimal_and_default_profiles_explicitly_include_jobs_and_services() {
    assert_eq!(
        spore_harness::config::MINIMAL_PROFILE_TOOLS,
        ["read", "search", "write", "edit", "bash", "jobs", "service"]
    );
    let minimal = Config {
        tools: spore_harness::config::MINIMAL_PROFILE_TOOLS
            .iter()
            .map(|name| (*name).into())
            .collect(),
        ..Default::default()
    };
    assert_eq!(minimal.validate(), Ok(()));
    assert_eq!(
        minimal.tools,
        ["read", "search", "write", "edit", "bash", "jobs", "service"]
            .map(str::to_string)
            .to_vec()
    );
    assert!(
        !minimal
            .effective_deferred_tools()
            .iter()
            .any(|name| name == "jobs" || name == "service"),
        "minimal jobs and service schemas stay eager"
    );
    let mut without_bash = minimal.clone();
    without_bash.tools.retain(|tool| tool != "bash");
    assert_eq!(
        without_bash.validate(),
        Err("managed jobs require enabled bash".into())
    );
    assert_eq!(
        Config::default().tools,
        spore_protocol::settings::DEFAULT_TOOLS
            .map(str::to_string)
            .to_vec()
    );
}

fn private_directory(path: &std::path::Path) {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &std::path::Path, value: &serde_json::Value) {
    use std::os::unix::fs::PermissionsExt;
    private_directory(path.parent().unwrap());
    std::fs::write(path, value.to_string()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn saved_job(session: &str, id: &str, started_at: u64, finished_at: u64) -> serde_json::Value {
    json!({
        "session_id": session,
        "id": id,
        "command": format!("printf {id}"),
        "command_preview": format!("printf {id}"),
        "timeout_ms": 1000,
        "status": "succeeded",
        "sequence": 1,
        "started_at": started_at,
        "finished_at": finished_at,
        "output": {"stdout": "", "stderr": "", "exit_code": 0, "truncated": false},
        "error": null
    })
}

/// A saved job whose timestamps are recent, offset by the given seconds.
fn recent_job(session: &str, id: &str, started_at: u64, finished_at: u64) -> serde_json::Value {
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 3600;
    saved_job(session, id, base + started_at, base + finished_at)
}

#[tokio::test]
async fn listing_reports_saved_jobs_across_sessions_with_filter_and_timestamps() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    let handle = manager.handle();
    let command = format!("true # {}", "x".repeat(300));
    handle
        .start("session-one", "build", &command, 1000)
        .await
        .unwrap();
    handle
        .wait("session-one", "build", 3000, CancellationToken::new())
        .await
        .unwrap();
    let all = jobs::list(state.path(), None).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].session_id, "session-one");
    assert_eq!(all[0].id, "build");
    assert_eq!(all[0].status, JobStatus::Succeeded);
    assert_eq!(all[0].command.chars().count(), 160);
    assert!(all[0].command.starts_with("true # "));
    assert!(all[0].started_at > 0);
    assert!(all[0].finished_at >= all[0].started_at);
    assert_eq!(jobs::list(state.path(), Some("session-one")).unwrap(), all);
    assert!(
        jobs::list(state.path(), Some("missing-session"))
            .unwrap()
            .is_empty()
    );
    manager.select("session-two").await.unwrap();
    handle
        .start("session-two", "test", "printf second", 1000)
        .await
        .unwrap();
    handle
        .wait("session-two", "test", 3000, CancellationToken::new())
        .await
        .unwrap();
    let all = jobs::list(state.path(), None).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter()
            .map(|job| job.session_id.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["session-one", "session-two"].into_iter().collect()
    );
    assert_eq!(
        jobs::list(state.path(), Some("session-two")).unwrap()[0].id,
        "test"
    );
    assert_eq!(jobs::list(state.path(), None).unwrap(), all);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[test]
fn listing_skips_invalid_public_symlinked_and_mismatched_records() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("jobs");
    let session = root.join("session-one");
    let valid = recent_job("session-one", "valid", 10, 11);
    private_file(&session.join("valid.json"), &valid);
    private_file(
        &session.join("bad.json"),
        &json!({"session_id":"session-one","id":"bad"}),
    );
    private_file(
        &session.join("public.json"),
        &recent_job("session-one", "public", 20, 21),
    );
    std::fs::set_permissions(
        session.join("public.json"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    symlink(session.join("valid.json"), session.join("link.json")).unwrap();
    private_file(
        &session.join("other.json"),
        &recent_job("another-session", "other", 30, 31),
    );
    let public = root.join("public-session");
    private_directory(&public);
    private_file(
        &public.join("job.json"),
        &recent_job("public-session", "job", 40, 41),
    );
    std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&session, root.join("linked-session")).unwrap();

    let jobs = jobs::list(state.path(), None).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, "valid");
    assert_eq!(
        jobs::list(state.path(), Some("public-session")).unwrap(),
        []
    );
    assert_eq!(
        jobs::list(state.path(), Some("../escape"))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
    // Listing is read-only and never creates the writer lock.
    assert!(!session.join("lock").exists());
}

#[test]
fn listing_bounds_newest_first_and_legacy_records_default_display_fields() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("jobs");
    let session = root.join("session");
    private_file(
        &session.join("old.json"),
        &json!({
            "session_id": "session",
            "id": "old",
            "command": "printf legacy",
            "timeout_ms": 1000,
            "status": "succeeded",
            "sequence": 1,
            "output": {"stdout": "legacy", "stderr": "", "exit_code": 0, "truncated": false},
            "error": null
        }),
    );
    private_file(
        &session.join("middle.json"),
        &recent_job("session", "middle", 20, 21),
    );
    private_file(
        &session.join("newest.json"),
        &recent_job("session", "newest", 30, 31),
    );
    let listed = jobs::list(state.path(), Some("session")).unwrap();
    assert_eq!(
        listed.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
        ["newest", "middle"]
    );
    // Legacy records have no finish time, so they count as expired and go.
    assert!(!session.join("old.json").exists());

    for index in 0..1100 {
        let session = format!("session-{:03}", index % 12);
        private_file(
            &root.join(&session).join(format!("job-{index:04}.json")),
            &recent_job(&session, &format!("job-{index:04}"), index + 1, index + 2),
        );
    }
    let all = jobs::list(state.path(), None).unwrap();
    assert_eq!(all.len(), 1024);
    assert_eq!(all[0].id, "job-1099");
    assert_eq!(all.last().unwrap().id, "job-0076");

    let many = tempfile::tempdir().unwrap();
    for index in 0..260 {
        let session = format!("session-{index:03}");
        private_file(
            &many.path().join("jobs").join(&session).join("job.json"),
            &recent_job(&session, "job", index + 1, index + 2),
        );
    }
    assert_eq!(jobs::list(many.path(), None).unwrap().len(), 256);
}

fn seq(mut job: serde_json::Value, sequence: u64) -> serde_json::Value {
    job["sequence"] = json!(sequence);
    job
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test]
async fn running_job_restores_as_interrupted_past_the_retired_sequence_cap() {
    let (_work, state, env) = setup().await;
    let dir = state.path().join("jobs/session");
    private_file(
        &dir.join("finished.json"),
        &seq(recent_job("session", "finished", 10, 11), 128),
    );
    // A record saved by an older build keeps its inert continuation fields.
    private_file(
        &dir.join("pending.json"),
        &json!({"session_id":"session","id":"pending","command":"true","timeout_ms":1000,"status":"running","sequence":0,"output":null,"error":null,"owner_turn":"turn-1","delivery":"pending","event":"evt-7","intent":{"objective":"watch the build","workspace":"/tmp","owner_turn":"turn-1"}}),
    );
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let restored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("pending.json")).unwrap()).unwrap();
    assert_eq!(restored["status"], "interrupted");
    assert_eq!(restored["sequence"], 129);
    let result = manager
        .handle()
        .start("session", "pending", "true", 1000)
        .await
        .unwrap();
    assert_eq!(result.status, JobStatus::Interrupted);
    assert_eq!(result.sequence, 129);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn completed_jobs_continue_past_the_retired_sequence_cap() {
    let (_work, state, env) = setup().await;
    private_file(
        &state.path().join("jobs/session/finished.json"),
        &seq(recent_job("session", "finished", 10, 11), 128),
    );
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle.start("session", "next", "true", 1000).await.unwrap();
    let completed = handle
        .wait("session", "next", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(completed.status, JobStatus::Succeeded);
    assert_eq!(completed.sequence, 129);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn jobs_older_than_a_day_are_deleted_when_listed_or_opened() {
    let (_work, state, env) = setup().await;
    let dir = state.path().join("jobs/session-one");
    let old = now() - 2 * 24 * 60 * 60;
    private_file(
        &dir.join("old.json"),
        &saved_job("session-one", "old", old, old),
    );
    private_file(
        &state.path().join("jobs/session-two/stale.json"),
        &saved_job("session-two", "stale", old, old),
    );
    let fresh = now() - 60;
    private_file(
        &dir.join("fresh.json"),
        &seq(saved_job("session-one", "fresh", fresh, fresh), 3),
    );
    // Listing every session removes expired records and keeps recent ones.
    let all = jobs::list(state.path(), None).unwrap();
    assert_eq!(
        all.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
        ["fresh"]
    );
    assert!(!dir.join("old.json").exists());
    assert!(!state.path().join("jobs/session-two/stale.json").exists());
    // Opening a session prunes its own expired records too.
    private_file(
        &dir.join("old2.json"),
        &seq(saved_job("session-one", "old2", old, old), 2),
    );
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    assert!(!dir.join("old2.json").exists());
    assert!(dir.join("fresh.json").exists());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn each_completion_is_announced_once_even_after_reopening() {
    let (_work, state, env) = setup().await;
    let dir = state.path().join("jobs/session-one");
    let fresh = now() - 60;
    private_file(
        &dir.join("fresh.json"),
        &seq(saved_job("session-one", "fresh", fresh, fresh), 3),
    );
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session-one", "run", "true", 1000)
        .await
        .unwrap();
    handle
        .wait("session-one", "run", 3000, CancellationToken::new())
        .await
        .unwrap();
    let claimed = handle.claim_completions("session-one").await.unwrap();
    let mut ids: Vec<_> = claimed.iter().map(|job| job.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["fresh", "run"]);
    assert!(
        handle
            .claim_completions("session-one")
            .await
            .unwrap()
            .is_empty()
    );
    manager.shutdown().await.unwrap();
    drop(manager);
    drop(handle);
    // A new connection to the same session stays quiet.
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    assert!(
        manager
            .handle()
            .claim_completions("session-one")
            .await
            .unwrap()
            .is_empty()
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_running_job_output_can_be_read_before_it_finishes() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session-one", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start(
            "session-one",
            "live",
            "echo first; sleep 3; echo last",
            10_000,
        )
        .await
        .unwrap();
    let mut seen = String::new();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Ok(value) = jobs::output(state.path(), "session-one", "live") {
            seen = value["output"]["stdout"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if seen.contains("first") {
                assert_eq!(value["job"]["status"], "running");
                assert!(!seen.contains("last"));
                break;
            }
        }
    }
    assert!(seen.contains("first"), "no live output: {seen:?}");
    handle
        .wait("session-one", "live", 8000, CancellationToken::new())
        .await
        .unwrap();
    let done = jobs::output(state.path(), "session-one", "live").unwrap();
    assert!(done["output"]["stdout"].as_str().unwrap().contains("last"));
    assert!(
        !state
            .path()
            .join("jobs/session-one/live/live.stdout")
            .exists()
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

/// SBX-05 E1 to E3: the range of `timeout_ms` in the tool call matches the
/// schema, and each rejection names the real range.
#[tokio::test]
async fn sbx05_the_tool_accepts_the_schema_range_and_names_it_on_rejection() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let tool = JobTool::new(
        manager.handle(),
        ToolPolicy::new(Mode::Act, ["jobs", "bash"]),
    );
    let start = |id: &str, timeout: serde_json::Value| {
        json!({
            "action": "start", "id": id, "command": "true",
            "timeout_ms": timeout,
        })
    };
    // E1: one hour was refused through the sandbox before the fix.
    for (id, value) in [("one", 1), ("hour", 3_600_000), ("day", 86_400_000)] {
        tool.execute(
            start(id, json!(value)),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_or_else(|error| panic!("{value}: {error}"));
    }
    // E2 and E3: the text names the maximum.
    for (id, value) in [("high", json!(86_400_001)), ("zero", json!(0))] {
        let text = tool
            .execute(
                start(id, value.clone()),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(text.contains("between 1 and 86400000"), "{value}: {text}");
    }
    // A negative number gets the same message as zero.
    for value in [json!(-1), json!(i64::MIN)] {
        let negative = tool
            .execute(
                start("negative", value.clone()),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            negative.contains("between 1 and 86400000"),
            "{value}: {negative}"
        );
    }
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

async fn run_jobs(handle: &jobs::Handle, session: &str, from: usize, to: usize) {
    for index in from..to {
        let id = format!("job-{index}");
        handle.start(session, &id, "true", 5000).await.unwrap();
        handle
            .wait(session, &id, 5000, CancellationToken::new())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_129th_job_starts_after_settled_completions_are_consumed() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "cap", env.clone()).unwrap();
    let handle = manager.handle();
    run_jobs(&handle, "cap", 0, 128).await;
    // Unconsumed completions are protected, so the store stays full.
    let error = handle
        .start("cap", "job-128", "true", 5000)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("history limit"), "{error}");
    assert_eq!(handle.claim_completions("cap").await.unwrap().len(), 128);
    // The oldest settled record gives way. The new job runs.
    handle.start("cap", "job-128", "true", 5000).await.unwrap();
    assert_eq!(
        handle
            .wait("cap", "job-128", 5000, CancellationToken::new())
            .await
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    assert!(
        handle.output("cap", "job-0").await.is_err(),
        "oldest evicted"
    );
    assert!(handle.output("cap", "job-1").await.is_ok());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_jobs_are_never_evicted_to_free_capacity() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "busy", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("busy", "long", "sleep 5", 20_000)
        .await
        .unwrap();
    run_jobs(&handle, "busy", 0, 127).await;
    handle.claim_completions("busy").await.unwrap();
    handle.start("busy", "extra", "true", 5000).await.unwrap();
    assert_eq!(
        handle.output("busy", "long").await.unwrap()["job"]["status"],
        "running"
    );
    handle.cancel("busy", "long").await.unwrap();
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn reopening_an_overfull_store_prunes_settled_records_and_keeps_the_rest() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "reopen", env.clone()).unwrap();
    let handle = manager.handle();
    run_jobs(&handle, "reopen", 0, 128).await;
    handle.claim_completions("reopen").await.unwrap();
    manager.shutdown().await.unwrap();
    drop(handle);
    drop(manager);
    let directory = state.path().join("jobs/reopen");
    let template = std::fs::read(directory.join("job-5.json")).unwrap();
    for extra in 0..2u64 {
        let mut value: serde_json::Value = serde_json::from_slice(&template).unwrap();
        let id = format!("extra-{extra}");
        value["id"] = json!(id);
        value["sequence"] = json!(1000 + extra);
        if value["delivery"] != "none" {
            value["event"] = json!("");
        }
        let path = directory.join(format!("{id}.json"));
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    let manager = Manager::open(state.path().into(), "reopen", env.clone()).unwrap();
    let handle = manager.handle();
    let remaining = std::fs::read_dir(&directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        })
        .count();
    assert_eq!(remaining, 128);
    handle.start("reopen", "after", "true", 5000).await.unwrap();
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_store_full_of_unconsumed_records_fails_closed_with_a_named_error() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "stuck", env.clone()).unwrap();
    let handle = manager.handle();
    run_jobs(&handle, "stuck", 0, 128).await;
    manager.shutdown().await.unwrap();
    drop(handle);
    drop(manager);
    let directory = state.path().join("jobs/stuck");
    let template = std::fs::read(directory.join("job-5.json")).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&template).unwrap();
    value["id"] = json!("extra");
    value["sequence"] = json!(5000);
    let path = directory.join("extra.json");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let error = Manager::open(state.path().into(), "stuck", env.clone())
        .err()
        .expect("unconsumed records are not evicted");
    assert!(error.to_string().contains("job count exceeds"), "{error}");
    let kept = std::fs::read_dir(&directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        })
        .count();
    assert_eq!(kept, 129, "nothing was deleted");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_outlives_a_job_deadline_and_has_no_timeout() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let service = handle
        .start_service("session", "db", "sleep 5")
        .await
        .unwrap();
    assert_eq!(service.kind, JobKind::Service);
    assert_eq!(service.status, JobStatus::Running);
    handle
        .start("session", "probe", "sleep 5", 200)
        .await
        .unwrap();
    let probe = handle
        .wait("session", "probe", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(probe.exit_code, Some(124));
    let live = handle.status("session", "db").await.unwrap();
    assert_eq!(live.kind, JobKind::Service);
    assert_eq!(live.status, JobStatus::Running);
    assert_eq!(
        handle
            .start_service("session", "db", "sleep 5")
            .await
            .unwrap()
            .id,
        "db"
    );
    handle.cancel("session", "db").await.unwrap();
    let stopped = handle
        .wait("session", "db", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_tool_starts_lists_and_stops_only_services() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    for policy in [
        ToolPolicy::new(Mode::Ask, ["service", "bash"]),
        ToolPolicy::new(Mode::Act, ["jobs", "bash"]),
        ToolPolicy::new(Mode::Act, ["service"]),
    ] {
        let tool = ServiceTool::new(handle.clone(), policy);
        assert!(
            tool.execute(
                json!({"action":"start","id":"denied","command":"sleep 5"}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
        assert!(handle.list("session").await.unwrap().is_empty());
    }
    let tool = ServiceTool::new(
        handle.clone(),
        ToolPolicy::new(Mode::Act, ["service", "bash"]),
    );
    let started = tool
        .execute(
            json!({"action":"start","id":"db","command":"sleep 5"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(started.contains("\"kind\":\"service\""), "{started}");
    let refused = tool
        .execute(
            json!({"action":"start","id":"timed","command":"sleep 5","timeout_ms":1}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("unknown field"), "{refused}");
    let list = tool
        .execute(
            json!({"action":"list"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(list.contains("\"db\""), "{list}");
    handle
        .start("session", "build", "printf done", 1000)
        .await
        .unwrap();
    handle
        .wait("session", "build", 3000, CancellationToken::new())
        .await
        .unwrap();
    let error = tool
        .execute(
            json!({"action":"stop","id":"build"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("is a job, not a service"),
        "{error}"
    );
    tool.execute(
        json!({"action":"stop","id":"db"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_runs_at_most_five_services() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    for index in 0..5 {
        handle
            .start_service("session", &format!("db-{index}"), "sleep 30")
            .await
            .unwrap();
    }
    let error = handle
        .start_service("session", "db-6", "sleep 30")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 5 services"), "{error}");
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_service_that_exits_by_itself_becomes_terminal() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start_service("session", "once", "printf done")
        .await
        .unwrap();
    let finished = handle
        .wait("session", "once", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(finished.status, JobStatus::Succeeded);
    assert_eq!(finished.exit_code, Some(0));
    let listed = handle.list("session").await.unwrap();
    let once = listed
        .iter()
        .find(|entry| entry.id == "once")
        .expect("the service is listed");
    assert_eq!(once.exit_code, Some(0), "a later list keeps the exit code");
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_shutdown_stops_a_running_service() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start_service("session", "db", "sleep 30")
        .await
        .unwrap();
    manager.shutdown().await.unwrap();
    let stopped = handle.status("session", "db").await.unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_sends_sigterm_before_the_hard_kill() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start(
            "session",
            "trap",
            "trap 'printf done > marker; exit 0' TERM; while :; do sleep 0.05; done",
            60_000,
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    handle.cancel("session", "trap").await.unwrap();
    let stopped = handle
        .wait("session", "trap", 3000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    assert_eq!(
        std::fs::read_to_string(work.path().join("marker")).unwrap(),
        "done",
        "the trap ran before the hard kill"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_deadline_sends_sigterm_and_keeps_exit_124() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start(
            "session",
            "deadline",
            "trap 'printf done > marker; exit 0' TERM; while :; do sleep 0.05; done",
            300,
        )
        .await
        .unwrap();
    let done = handle
        .wait("session", "deadline", 8000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(done.exit_code, Some(124), "a deadline keeps exit 124");
    assert_eq!(
        std::fs::read_to_string(work.path().join("marker")).unwrap(),
        "done",
        "the trap ran before the hard kill"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_process_that_ignores_sigterm_is_killed_after_the_grace() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start(
            "session",
            "stubborn",
            "trap '' TERM; while :; do sleep 0.05; done",
            60_000,
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let began = std::time::Instant::now();
    handle.cancel("session", "stubborn").await.unwrap();
    let done = handle
        .wait("session", "stubborn", 9000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(done.status, JobStatus::Cancelled);
    assert!(
        began.elapsed() >= std::time::Duration::from_secs(4),
        "the grace ran before the kill: {:?}",
        began.elapsed()
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_later_turn_reads_a_running_service() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start_service("session", "db", "printf ready; sleep 30")
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // A later turn sees the same session through a fresh handle.
    let later = manager.handle();
    let listed = later.list("session").await.unwrap();
    assert!(
        listed.iter().any(|entry| entry.id == "db"
            && entry.kind == JobKind::Service
            && entry.status == JobStatus::Running),
        "the service survives into the next turn"
    );
    let output = later.output("session", "db").await.unwrap();
    assert_eq!(output["job"]["id"], "db");
    assert_eq!(output["job"]["kind"], "service");
    later.cancel("session", "db").await.unwrap();
    let stopped = later
        .wait("session", "db", 9000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    let final_output = later.output("session", "db").await.unwrap();
    assert!(
        final_output["output"]["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("ready"),
        "{final_output}"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_start_returns_exit_124_at_the_job_deadline() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let tool = JobTool::new(handle.clone(), ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
    let response = tool
        .execute(
            json!({"action":"start","id":"deadline","command":"sleep 10","timeout_ms":200}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(result["status"], "timed_out");
    assert_eq!(result["exit_code"], 124);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_start_returns_cancelled_when_the_turn_stops() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let handle = handle.clone();
        let env = env.clone();
        let cancel = cancel.clone();
        async move {
            let tool = JobTool::new(handle, ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
            tool.execute(
                json!({"action":"start","id":"cancel","command":"sleep 10","timeout_ms":60000}),
                env.as_ref(),
                cancel,
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    cancel.cancel();
    let result = task.await.unwrap();
    assert!(
        matches!(result, Err(ExecutionError::Cancelled)),
        "{result:?}"
    );
    let stopped = handle
        .wait("session", "cancel", 9000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_a_harness_deadline_reports_timed_out() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    for (id, command, timeout, status, exit_code) in [
        ("deadline", "sleep 10", 200, JobStatus::TimedOut, 124),
        ("self", "exit 124", 1000, JobStatus::Failed, 124),
        ("cancel", "exit 130", 1000, JobStatus::Cancelled, 130),
        ("killed", "kill -9 $$", 1000, JobStatus::Failed, 137),
    ] {
        handle.start("session", id, command, timeout).await.unwrap();
        let done = handle
            .wait("session", id, 9000, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(done.status, status, "{id}: {done:?}");
        assert_eq!(done.exit_code, Some(exit_code), "{id}");
    }
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_job_budget_warns_only_above_the_budget() {
    fn start(value: &str) -> serde_json::Value {
        serde_json::from_str(value).unwrap()
    }
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let tool = JobTool::new(handle.clone(), ToolPolicy::new(Mode::Act, ["jobs", "bash"]));
    // E3: no budget, so a 3600000 ms start has no warning.
    let response = tool
        .execute(
            json!({"action":"start","id":"nobudget","command":"true","timeout_ms":3600000}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(start(&response).get("warning").is_none(), "{response}");
    // E1: the 600000 ms default is below a 3600000 ms budget.
    let tool = tool.with_task_budget(Some(3_600_000));
    let response = tool
        .execute(
            json!({"action":"start","id":"default","command":"true"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(start(&response).get("warning").is_none(), "{response}");
    // E2: a value equal to the budget gives no warning.
    let tool = tool.with_task_budget(Some(1000));
    let response = tool
        .execute(
            json!({"action":"start","id":"equal","command":"true","timeout_ms":1000}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(start(&response).get("warning").is_none(), "{response}");
    // E4: above the budget gives a warning and keeps the exit status.
    let response = tool
        .execute(
            json!({"action":"start","id":"above","command":"true","timeout_ms":2000}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = start(&response);
    assert!(
        value["warning"].as_str().unwrap_or("").contains("above"),
        "{value}"
    );
    assert_eq!(value["status"], "succeeded");
    assert_eq!(value["exit_code"], 0);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_all_ends_every_service_and_returns_an_empty_list_when_none_run() {
    let (_work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start_service("session", "web", "sleep 300")
        .await
        .unwrap();
    handle
        .start_service("session", "db", "sleep 300")
        .await
        .unwrap();
    let stopped = handle.stop_all_services().await.unwrap();
    assert_eq!(stopped.len(), 2, "{stopped:?}");
    assert!(
        stopped
            .iter()
            .all(|summary| summary.kind == JobKind::Service),
        "{stopped:?}"
    );
    // E4: a second call finds no running service and returns an empty list.
    for id in ["web", "db"] {
        handle
            .wait("session", id, 9000, CancellationToken::new())
            .await
            .unwrap();
    }
    let empty = handle.stop_all_services().await.unwrap();
    assert!(empty.is_empty(), "{empty:?}");
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn another_session_keeps_its_services() {
    let (_work, state, env) = setup().await;
    let one = Manager::open(state.path().into(), "one", env.clone()).unwrap();
    let two = Manager::open(state.path().into(), "two", env.clone()).unwrap();
    one.handle()
        .start_service("one", "a", "sleep 300")
        .await
        .unwrap();
    two.handle()
        .start_service("two", "b", "sleep 300")
        .await
        .unwrap();
    let stopped = two.handle().stop_all_services().await.unwrap();
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0].id, "b");
    let left = one.handle().status("one", "a").await.unwrap();
    assert_eq!(left.status, JobStatus::Running);
    one.shutdown().await.unwrap();
    two.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_running_record_from_a_dead_server_is_interrupted_once() {
    use std::os::unix::fs::DirBuilderExt;
    let (_work, state, env) = setup().await;
    // Build the store of a server that is gone: one Running service record and
    // the pid of a live group in its own process group.
    let root = state.path().join("jobs").join("session");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root.join("live"))
        .unwrap();
    let mut child = std::process::Command::new("setsid")
        .args(["sleep", "300"])
        .spawn()
        .unwrap();
    let pid = child.id();
    std::fs::write(root.join("live").join("web.pid"), pid.to_string()).unwrap();
    std::fs::write(
        root.join("web.json"),
        "{\"session_id\":\"session\",\"id\":\"web\",\"kind\":\"service\",\"command\":\"sleep 300\",\"timeout_ms\":0,\"status\":\"running\",\"sequence\":0,\"output\":null,\"error\":null}",
    )
    .unwrap();
    std::fs::set_permissions(
        root.join("web.json"),
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let record = manager.handle().status("session", "web").await.unwrap();
    assert_eq!(record.status, JobStatus::Interrupted);
    assert_eq!(record.sequence, 1, "one notice");
    // E2: the recorded group is stopped, so the sleeping child ends. A zombie
    // still has a /proc entry, so the state Z also counts as ended.
    let mut gone = false;
    for _ in 0..60 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        if stat.is_empty() || stat.split_whitespace().nth(2) == Some("Z") {
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let _ = child.wait();
    assert!(gone, "the recorded group {pid} still runs");
    // E3: the terminal record is not reconciled a second time.
    let again = manager.handle().status("session", "web").await.unwrap();
    assert_eq!(again.sequence, 1);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn wait_for_port(port: u16) -> bool {
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn a_cancelled_job_that_listens_names_its_port_and_suggests_a_service() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let port = free_port();
    let script = format!(
        "import socket,time\ns=socket.socket()\ns.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)\ns.bind((\"127.0.0.1\",{port}))\ns.listen()\ntime.sleep(60)\n"
    );
    handle
        .start(
            "session",
            "listener",
            &format!("python3 -c '{script}'"),
            60_000,
        )
        .await
        .unwrap();
    assert!(
        wait_for_port(port).await,
        "python3 must be available for this test"
    );
    handle.cancel("session", "listener").await.unwrap();
    let stopped = handle
        .wait("session", "listener", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    assert_eq!(stopped.kind, JobKind::Job, "the job keeps its kind");
    let output = handle.output("session", "listener").await.unwrap();
    let error = output["error"].as_str().unwrap_or_default();
    assert!(
        error.contains(&port.to_string()),
        "E5: the warning names the port: {error}"
    );
    assert!(
        error.contains("service start"),
        "E5: the warning suggests a service: {error}"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}

#[tokio::test]
async fn a_cancelled_job_that_closed_its_port_gives_no_warning() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    let port = free_port();
    let script = format!(
        "import socket,time\ns=socket.socket()\ns.bind((\"127.0.0.1\",{port}))\ns.close()\ntime.sleep(60)\n"
    );
    handle
        .start(
            "session",
            "closed",
            &format!("python3 -c '{script}'"),
            60_000,
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    handle.cancel("session", "closed").await.unwrap();
    let stopped = handle
        .wait("session", "closed", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    let output = handle.output("session", "closed").await.unwrap();
    let error = output["error"].as_str().unwrap_or_default();
    assert!(
        !error.contains("service start"),
        "E3: a closed port gives no warning: {error}"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}

#[tokio::test]
async fn a_dependency_that_is_unknown_or_already_done_is_refused_at_start() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    assert!(
        handle
            .start_with_deps("session", "dep", "true", 1000, vec!["missing".into()])
            .await
            .is_err(),
        "E4: an unknown id is refused"
    );
    assert!(
        handle
            .start_with_deps("session", "self", "true", 1000, vec!["self".into()])
            .await
            .is_err(),
        "E3: a self dependency is refused"
    );
    handle.start("session", "done", "true", 1000).await.unwrap();
    handle
        .wait("session", "done", 5000, CancellationToken::new())
        .await
        .unwrap();
    let error = handle
        .start_with_deps("session", "late", "true", 1000, vec!["done".into()])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("already ended"),
        "E4: a terminal provider is refused: {error}"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}

#[tokio::test]
async fn a_successful_provider_leaves_its_running_dependent_alone() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session", "db", "sleep .3", 5000)
        .await
        .unwrap();
    handle
        .start_with_deps("session", "app", "sleep .8", 5000, vec!["db".into()])
        .await
        .unwrap();
    let provider = handle
        .wait("session", "db", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(provider.status, JobStatus::Succeeded);
    assert_eq!(
        handle.status("session", "app").await.unwrap().status,
        JobStatus::Running,
        "E1: a successful provider leaves the dependent running"
    );
    let dependent = handle
        .wait("session", "app", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(dependent.status, JobStatus::Succeeded, "E1");
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}

#[tokio::test]
async fn a_failing_provider_blocks_a_running_dependent_and_wakes_its_wait() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session", "redis", "sleep .2; exit 1", 5000)
        .await
        .unwrap();
    handle
        .start_with_deps("session", "suite", "sleep 3", 10_000, vec!["redis".into()])
        .await
        .unwrap();
    let provider = handle
        .wait("session", "redis", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(provider.status, JobStatus::Failed);
    let started = std::time::Instant::now();
    let dependent = handle
        .wait("session", "suite", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(dependent.status, JobStatus::Blocked, "E5");
    assert!(
        started.elapsed() < std::time::Duration::from_millis(2000),
        "E5: a blocked dependent wakes its wait"
    );
    let again = handle.status("session", "suite").await.unwrap();
    assert_eq!(
        again.sequence, dependent.sequence,
        "E5: the block sends one notice"
    );
    let output = handle.output("session", "suite").await.unwrap();
    assert!(
        output["error"]
            .as_str()
            .unwrap_or_default()
            .contains("redis"),
        "the notice names the provider"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}

#[tokio::test]
async fn a_dependent_keeps_its_own_terminal_state_and_two_dependents_notice_once_each() {
    let (work, state, env) = setup().await;
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let handle = manager.handle();
    handle
        .start("session", "db", "sleep .4; exit 1", 5000)
        .await
        .unwrap();
    handle
        .start_with_deps("session", "early", "true", 5000, vec!["db".into()])
        .await
        .unwrap();
    handle
        .wait("session", "early", 5000, CancellationToken::new())
        .await
        .unwrap();
    handle
        .start_with_deps("session", "one", "sleep 2", 5000, vec!["db".into()])
        .await
        .unwrap();
    handle
        .start_with_deps("session", "two", "sleep 2", 5000, vec!["db".into()])
        .await
        .unwrap();
    let provider = handle
        .wait("session", "db", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(provider.status, JobStatus::Failed);
    assert_eq!(
        handle.status("session", "early").await.unwrap().status,
        JobStatus::Succeeded,
        "E2: a terminal dependent keeps its state"
    );
    let one = handle
        .wait("session", "one", 5000, CancellationToken::new())
        .await
        .unwrap();
    let two = handle
        .wait("session", "two", 5000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(one.status, JobStatus::Blocked, "E6");
    assert_eq!(two.status, JobStatus::Blocked, "E6");
    assert_eq!(
        handle.status("session", "one").await.unwrap().sequence,
        one.sequence,
        "E6: one notice for the first dependent"
    );
    assert_eq!(
        handle.status("session", "two").await.unwrap().sequence,
        two.sequence,
        "E6: one notice for the second dependent"
    );
    assert_ne!(
        one.sequence, two.sequence,
        "E6: each dependent has its own notice"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
    drop(work);
}
