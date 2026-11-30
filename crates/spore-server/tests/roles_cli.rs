use std::process::Command;

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME");
    command
}

fn paths(root: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    (workspace, root.join("state"))
}

fn run_with_root(args: &[&str]) -> (bool, String) {
    let root = tempfile::tempdir().unwrap();
    let (workspace, state) = paths(root.path());
    let output = server()
        .args(args)
        .arg("--backend")
        .arg("none")
        .arg("--no-delegate")
        .arg("--workspace")
        .arg(workspace)
        .arg("--state-dir")
        .arg(state)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn help_lists_model_role_prewalk_and_advisor_flags() {
    let output = server().arg("--help").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("--role ROLE=PROVIDER/MODEL"), "{text}");
    assert!(text.contains("--prewalk off|auto|on"), "{text}");
    assert!(text.contains("--prewalk-into ROLE"), "{text}");
    assert!(text.contains("--advisor|--no-advisor"), "{text}");
    assert!(text.contains("--advisor-role ROLE"), "{text}");
    assert!(
        text.contains("Explicit --model wins the default role"),
        "{text}"
    );
    assert!(
        text.contains("Credentials and billing routes stay separate"),
        "{text}"
    );
}

#[test]
fn invalid_role_values_fail_with_fixed_errors() {
    for (args, expected) in [
        (
            vec!["--role", "smol"],
            "model role assignment must be ROLE=provider/model",
        ),
        (
            vec!["--role", "watchdog=openai/model"],
            "model role must be default, smol, slow, plan, commit, vision, task, or advisor",
        ),
        (
            vec!["--role", "smol=unknown/model"],
            "model role route must be provider/model or an object with provider and model",
        ),
        (
            vec!["--role", "smol=openai/"],
            "model role model must be 1 to 256 non-control characters",
        ),
        (
            vec!["--prewalk", "always"],
            "prewalk must be off, auto, or on",
        ),
        (
            vec!["--prewalk-into", "watchdog"],
            "model role must be default, smol, slow, plan, commit, vision, task, or advisor",
        ),
        (
            vec!["--prewalk", "auto"],
            "prewalk_into requires a configured model role",
        ),
        (
            vec!["--advisor", "--advisor-role", "smol"],
            "advisor role requires a configured model role",
        ),
    ] {
        let output = server().args(&args).output().unwrap();
        assert!(!output.status.success(), "{args:?}");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(text.contains(expected), "{args:?}: {text}");
    }
}

#[test]
fn valid_role_flags_are_accepted_before_normal_startup() {
    let (success, text) = run_with_root(&[
        "--role",
        "smol=openai/gpt-4.1-mini",
        "--role",
        "plan=claude/claude-opus-4-6",
        "--role",
        "task=opencode/kimi-k3",
        "--prewalk",
        "auto",
        "--prewalk-into",
        "smol",
        "--advisor",
        "--advisor-role",
        "default",
        "--model",
        "explicit-model",
    ]);
    assert!(success, "{text}");
    assert!(!text.contains("invalid"), "{text}");
}

#[test]
fn enabled_roles_require_their_exact_routes() {
    let output = server()
        .args(["--role", "slow=openai/slow-model", "--prewalk", "auto"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("prewalk_into requires a configured model role"),
        "{text}"
    );

    let output = server()
        .args([
            "--role",
            "slow=openai/slow-model",
            "--advisor",
            "--advisor-role",
            "advisor",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("advisor role requires a configured model role"),
        "{text}"
    );
}
