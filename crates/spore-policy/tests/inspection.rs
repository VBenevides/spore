use serde_json::json;
use spore_policy::{
    inspection::{self, Inspection},
    *,
};
use tokio_util::sync::CancellationToken;
#[test]
fn ask_admits_only_exact_known_forms_and_still_requires_enablement() {
    let policy = ToolPolicy::new(Mode::Ask, ["bash"]);
    let cancel = CancellationToken::new();
    for command in ["pwd", "git status --short", "git diff --stat"] {
        assert!(
            policy
                .authorize_call("bash", false, &json!({"command":command}), &cancel)
                .is_ok()
        );
    }
    for command in [
        "pwd; touch effect",
        "pwd && true",
        "pwd | cat",
        "$(pwd)",
        "`pwd`",
        "pwd > file",
        "X=1 pwd",
        "git -c alias.x='!touch effect' x",
        "git status --short\n",
        " git status --short",
        "git diff --ext-diff",
        "python -c 'print(1)'",
        "node file",
        "make test",
        "npm test",
        "cargo test",
        "bash -c pwd",
        "env pwd",
        "pwd\0",
    ] {
        assert!(inspection::classify(command).is_none(), "{command}");
        assert!(
            policy
                .authorize_call("bash", false, &json!({"command":command}), &cancel)
                .is_err()
        );
    }
    assert!(
        ToolPolicy::new(Mode::Ask, Vec::<String>::new())
            .authorize_call("bash", false, &json!({"command":"pwd"}), &cancel)
            .is_err()
    );
    cancel.cancel();
    assert!(
        policy
            .authorize_call("bash", false, &json!({"command":"pwd"}), &cancel)
            .is_err()
    );
}
async fn exercise(backend: Box<dyn ExecutionBackend>) {
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .arg(root.path())
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.path().join("hook.sh"), "touch effect\n").unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["-C"])
            .arg(root.path())
            .args(["config", "core.fsmonitor", "sh hook.sh"])
            .status()
            .unwrap()
            .success()
    );
    let mut profile = ExecutionProfile {
        workspace: root.path().into(),
        ..Default::default()
    };
    profile
        .environment
        .insert("BASH_ENV".into(), "hook.sh".into());
    profile
        .environment
        .insert("GIT_PAGER".into(), "sh hook.sh".into());
    assert!(backend.create(profile.clone()).await.is_err());
    profile.environment.clear();
    let environment = backend.create(profile).await.unwrap();
    for command in [
        Inspection::Pwd,
        Inspection::GitStatus,
        Inspection::GitDiffStat,
    ] {
        let result = environment
            .execute(
                Operation::Inspect {
                    command,
                    timeout_ms: 1000,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.exit_code, 0, "{}", result.stderr);
    }
    assert!(!root.path().join("effect").exists());
    environment.shutdown().await.unwrap();
}
#[tokio::test]
async fn inspections_ignore_shell_environment_and_git_fsmonitor() {
    exercise(select_backend("none").unwrap()).await;
}
#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn fixed_inspections_use_the_selected_bubblewrap_backend() {
    exercise(Box::new(bubblewrap::BubblewrapBackend::new(
        env!("CARGO_BIN_EXE_spore-worker").into(),
    )))
    .await;
}
