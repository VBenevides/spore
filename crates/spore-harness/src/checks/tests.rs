use super::*;
use crate::jobs::Manager;
use spore_policy::{ExecutionProfile, Mode, select_backend};

async fn setup(
    script: &str,
    input: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<dyn ExecutionEnvironment>,
    Manager,
    Checks,
) {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("source.txt"), input).unwrap();
    std::fs::write(work.path().join("check.sh"), script).unwrap();
    let bytes =
        json!({"checks":{"compile":{"program":"/bin/sh","arguments":["check.sh"]}}}).to_string();
    std::fs::write(work.path().join("commands.json"), &bytes).unwrap();
    let mut config = Config {
        workspace: work.path().into(),
        tools: vec![
            "write".into(),
            "edit".into(),
            "jobs".into(),
            "bash".into(),
            "checks".into(),
        ],
        mode: Mode::Act,
        ..Default::default()
    };
    config.project_trust.push(crate::project_trust::Approval {
        project_root: work.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(bytes.as_bytes())),
    });
    config.background_checks.insert(
        "compile".into(),
        Check {
            configuration: "commands.json".into(),
            command: "compile".into(),
            inputs: vec!["source.txt".into(), "check.sh".into()],
            timeout_ms: 3000,
        },
    );
    assert!(config.validate().is_ok());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: work.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let checks = Checks::new(config, manager.handle());
    (work, state, env, manager, checks)
}

async fn settle(checks: &Checks) {
    for job in checks.jobs.list("session").await.unwrap() {
        checks
            .jobs
            .wait("session", &job.id, 5000, CancellationToken::new())
            .await
            .unwrap();
    }
}
async fn status(checks: &Checks, env: &dyn ExecutionEnvironment) -> Value {
    let output = checks
        .execute(
            json!({"action":"status","name":"compile"}),
            env,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    serde_json::from_str(&output).unwrap()
}

#[tokio::test]
async fn unchanged_inputs_reuse_jobs_and_existing_failures_are_not_new() {
    let (work, _state, env, manager, checks) =
        setup("printf x >> count; printf existing; exit 1\n", "one").await;
    checks
        .execute(
            json!({"action":"run","name":"compile"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    settle(&checks).await;
    assert_eq!(
        status(&checks, env.as_ref()).await["classification"],
        "existing_failure"
    );
    checks
        .execute(
            json!({"action":"run","name":"compile"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(work.path().join("count")).unwrap(),
        "x"
    );
    std::fs::write(work.path().join("source.txt"), "two").unwrap();
    assert_eq!(status(&checks, env.as_ref()).await["stale"], true);
    checks
        .execute(
            json!({"action":"run","name":"compile"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    settle(&checks).await;
    assert_eq!(
        status(&checks, env.as_ref()).await["classification"],
        "existing_failure"
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("count")).unwrap(),
        "xx"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn relevant_edits_schedule_checks_and_report_new_failures() {
    let (_work, _state, env, manager, checks) = setup(
        "if grep -q bad source.txt; then printf regression; exit 1; fi\n",
        "good",
    )
    .await;
    let tools = wrap(&checks, spore_tools::builtins());
    let writer = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = writer
        .execute(
            json!({"path":"source.txt","content":"bad"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("write_succeeded"));
    settle(&checks).await;
    assert_eq!(
        status(&checks, env.as_ref()).await["classification"],
        "new_failure"
    );
    let count = checks.jobs.list("session").await.unwrap().len();
    let output = writer
        .execute(
            json!({"path":"other.txt","content":"unrelated"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!output.contains("background-checks"));
    assert_eq!(checks.jobs.list("session").await.unwrap().len(), count);
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn rapid_changes_cancel_obsolete_jobs_and_wait_cancellation_does_not_mutate() {
    // The first check must read the slow content and block when the second
    // write supersedes it.
    let (work, _state, env, manager, checks) = setup(
        "if grep -q slow source.txt; then touch started; sleep 10; fi\n",
        "good",
    )
    .await;
    let tools = wrap(&checks, spore_tools::builtins());
    let writer = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    writer
        .execute(
            json!({"path":"source.txt","content":"slow"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    // The marker proves the first job read "slow" and reached its sleep
    // instead of relying on scheduler timing under a loaded parallel run.
    let started = work.path().join("started");
    let mut observed = false;
    for _ in 0..400 {
        if std::fs::metadata(&started).is_ok() {
            observed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(observed, "background check did not reach its running state");
    writer
        .execute(
            json!({"path":"source.txt","content":"new"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    settle(&checks).await;
    assert_eq!(
        status(&checks, env.as_ref()).await["classification"],
        "clean"
    );
    assert!(
        checks
            .jobs
            .list("session")
            .await
            .unwrap()
            .iter()
            .any(|job| job.status == JobStatus::Cancelled)
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        writer
            .execute(
                json!({"path":"source.txt","content":"unexpected"}),
                env.as_ref(),
                cancel
            )
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("source.txt")).unwrap(),
        "new"
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn untrusted_commands_and_failed_checks_do_not_relabel_successful_writes() {
    let (work, _state, env, manager, checks) = setup("exit 0\n", "good").await;
    std::fs::write(work.path().join("commands.json"), "{}").unwrap();
    assert!(
        checks
            .execute(
                json!({"action":"run","name":"compile"}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    let tools = wrap(&checks, spore_tools::builtins());
    let writer = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = writer
        .execute(
            json!({"path":"source.txt","content":"changed"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("check_unavailable"));
    assert_eq!(
        std::fs::read_to_string(work.path().join("source.txt")).unwrap(),
        "changed"
    );
    assert!(checks.jobs.list("session").await.unwrap().is_empty());
    let mut denied = checks.clone();
    denied.config.mode = Mode::Ask;
    assert!(
        denied
            .execute(
                json!({"action":"run","name":"compile"}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[test]
fn check_configuration_is_closed_bounded_and_optional() {
    assert!(Config::default().background_checks.is_empty());
    let mut config = Config {
        tools: vec!["checks".into()],
        ..Default::default()
    };
    assert!(config.validate().is_err());
    config.tools.extend(["jobs".into(), "bash".into()]);
    config.background_checks.insert(
        "compile".into(),
        Check {
            configuration: "../commands.json".into(),
            command: "compile".into(),
            inputs: vec!["source.txt".into()],
            timeout_ms: 1000,
        },
    );
    assert!(config.validate().is_err());
    assert_eq!(quote("/bin/a'b"), "'/bin/a'\\''b'");
}

fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = directory.path().join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
    directory
}

fn tools(names: &[&str]) -> impl Fn(&str) -> bool {
    let names = names
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    move |name| names.contains(name)
}

fn approval(root: &std::path::Path, name: &str, bytes: &[u8]) -> crate::project_trust::Approval {
    crate::project_trust::Approval {
        project_root: root.canonicalize().unwrap(),
        configuration: name.into(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
    }
}

fn names(detection: &Detection) -> Vec<&str> {
    detection
        .checkers
        .iter()
        .map(|check| check.name.as_str())
        .collect()
}

#[test]
fn root_markers_detect_every_supported_language() {
    for (marker, language) in [
        ("Cargo.toml", "rust"),
        ("package.json", "node"),
        ("pyproject.toml", "python"),
        ("setup.cfg", "python"),
        ("requirements.txt", "python"),
        ("pytest.ini", "python"),
        ("tox.ini", "python"),
        ("go.mod", "go"),
    ] {
        let directory = workspace(&[(marker, "")]);
        let detection = detect_workspace(directory.path(), &[], false, &tools(&[]));
        assert!(
            detection.languages.iter().any(|value| value == language),
            "{marker} should detect {language}: {:?}",
            detection.languages
        );
    }
    let directory = workspace(&[("package.json", "{}"), ("tsconfig.json", "{}")]);
    let detection = detect_workspace(directory.path(), &[], false, &tools(&[]));
    assert_eq!(detection.languages, ["node", "typescript"]);

    for (marker, language) in [
        ("pom.xml", "java"),
        ("Gemfile", "ruby"),
        ("sample.sln", "dotnet"),
    ] {
        let directory = workspace(&[(marker, "")]);
        let detection = detect_workspace(directory.path(), &[], false, &tools(&[]));
        assert!(
            detection.languages.iter().any(|value| value == language),
            "{marker} should detect {language}"
        );
    }
}

#[test]
fn node_selects_only_existing_scripts() {
    let package = r#"{"scripts":{"test":"true","build":"true","lint":"true"}}"#;
    let directory = workspace(&[("package.json", package), ("package-lock.json", "{}")]);
    let approved = approval(directory.path(), "package.json", package.as_bytes());
    let detection = detect_workspace(directory.path(), &[approved], false, &tools(&["npm"]));
    assert_eq!(names(&detection), ["node-test", "node-build"]);
    assert_eq!(
        detection.checkers[0].command,
        format!("{} {} {}", quote("npm"), quote("run"), quote("test"))
    );
    assert_eq!(detection.checkers[0].language, "node");
    assert!(
        detection
            .checkers
            .iter()
            .all(|check| check.inputs.len() <= AUTO_INPUT_LIMIT)
    );

    let only_lint = r#"{"scripts":{"lint":"true"}}"#;
    let directory = workspace(&[("package.json", only_lint), ("package-lock.json", "{}")]);
    let approved = approval(directory.path(), "package.json", only_lint.as_bytes());
    let detection = detect_workspace(directory.path(), &[approved], false, &tools(&["npm"]));
    assert!(detection.checkers.is_empty());
    assert!(
        detection
            .skipped
            .iter()
            .any(|note| note.contains("no test"))
    );
}

#[test]
fn node_uses_one_unambiguous_lockfile() {
    let package = r#"{"scripts":{"test":"true"}}"#;
    for (lockfile, manager) in [
        ("package-lock.json", "npm"),
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lock", "bun"),
    ] {
        let directory = workspace(&[("package.json", package), (lockfile, "")]);
        let approved = approval(directory.path(), "package.json", package.as_bytes());
        let detection = detect_workspace(directory.path(), &[approved], false, &tools(&[manager]));
        assert_eq!(names(&detection), ["node-test"], "{lockfile}");
        assert!(
            detection.checkers[0]
                .command
                .starts_with(&format!("{} ", quote(manager))),
            "{lockfile}: {}",
            detection.checkers[0].command
        );
    }

    let directory = workspace(&[
        ("package.json", package),
        ("package-lock.json", "{}"),
        ("yarn.lock", ""),
    ]);
    let approved = approval(directory.path(), "package.json", package.as_bytes());
    let detection = detect_workspace(
        directory.path(),
        &[approved],
        false,
        &tools(&["npm", "yarn"]),
    );
    assert!(detection.checkers.is_empty());
    assert!(
        detection
            .skipped
            .iter()
            .any(|note| note.contains("multiple package-manager"))
    );
}

#[test]
fn node_package_requires_a_reviewed_hash() {
    let package = r#"{"scripts":{"test":"true"}}"#;
    let directory = workspace(&[("package.json", package), ("package-lock.json", "{}")]);
    let detection = detect_workspace(directory.path(), &[], false, &tools(&["npm"]));
    assert!(detection.checkers.is_empty());
    assert!(
        detection
            .skipped
            .iter()
            .any(|note| note.contains("untrusted or changed"))
    );
    let detection = detect_workspace(
        directory.path(),
        &[approval(directory.path(), "package.json", b"changed")],
        false,
        &tools(&["npm"]),
    );
    assert!(detection.checkers.is_empty());
}

#[test]
fn explicit_checks_suppress_detected_candidates() {
    let directory = workspace(&[("Cargo.toml", "")]);
    let detection = detect_workspace(
        directory.path(),
        &[],
        true,
        &tools(&["cargo", "cargo-clippy"]),
    );
    assert_eq!(detection.languages, ["rust"]);
    assert_eq!(detection.selection, "explicit");
    assert!(detection.checkers.is_empty());
    assert!(
        detection
            .skipped
            .iter()
            .any(|note| note.contains("background_checks"))
    );
}

#[test]
fn candidates_are_stable_bounded_and_deduplicated() {
    let package = r#"{"scripts":{"test":"true","build":"true","typecheck":"true"}}"#;
    let directory = workspace(&[
        ("Cargo.toml", ""),
        ("package.json", package),
        ("package-lock.json", "{}"),
        ("pyproject.toml", ""),
        ("tests/test_app.py", ""),
        ("go.mod", ""),
    ]);
    let approved = approval(directory.path(), "package.json", package.as_bytes());
    let available = tools(&["cargo", "cargo-clippy", "npm", "pytest", "go"]);
    let first = detect_workspace(
        directory.path(),
        std::slice::from_ref(&approved),
        false,
        &available,
    );
    let second = detect_workspace(directory.path(), &[approved], false, &available);
    assert_eq!(
        names(&first),
        ["rust-test", "rust-clippy", "node-test", "node-build"]
    );
    assert_eq!(names(&first), names(&second));
    assert_eq!(first.checkers.len(), AUTO_CHECK_LIMIT);
    let mut unique = std::collections::BTreeSet::new();
    for check in &first.checkers {
        assert!(unique.insert(check.name.clone()));
        assert!((1..=110_000).contains(&check.timeout_ms));
        assert!(!check.command.is_empty() && check.command.len() <= 128);
    }
    assert_eq!(first.languages, ["rust", "node", "python", "go"]);
}

#[test]
fn missing_tools_skip_candidates_instead_of_running_them() {
    let package = r#"{"scripts":{"test":"true"}}"#;
    let directory = workspace(&[
        ("Cargo.toml", ""),
        ("package.json", package),
        ("package-lock.json", "{}"),
        ("pytest.ini", ""),
        ("go.mod", ""),
    ]);
    let approved = approval(directory.path(), "package.json", package.as_bytes());
    let detection = detect_workspace(directory.path(), &[approved], false, &tools(&[]));
    assert!(detection.checkers.is_empty());
    assert!(detection.skipped.iter().any(|note| note.contains("cargo")));
    assert!(detection.skipped.iter().any(|note| note.contains("npm")));
    assert!(detection.skipped.iter().any(|note| note.contains("pytest")));
    assert!(
        detection
            .skipped
            .iter()
            .any(|note| note.contains("go not found"))
    );
}

#[test]
fn package_script_bodies_never_enter_commands() {
    let package =
        r#"{"scripts":{"test":"$(touch injected); echo `touch injected`","build":"a'b\"c"}}"#;
    let directory = workspace(&[("package.json", package), ("package-lock.json", "{}")]);
    let approved = approval(directory.path(), "package.json", package.as_bytes());
    let detection = detect_workspace(directory.path(), &[approved], false, &tools(&["npm"]));
    assert_eq!(names(&detection), ["node-test", "node-build"]);
    for check in &detection.checkers {
        assert!(!check.command.contains("injected"));
        assert!(!check.command.contains("touch"));
        assert!(!check.command.contains("echo"));
    }
    assert_eq!(
        detection.checkers[0].command,
        format!("{} {} {}", quote("npm"), quote("run"), quote("test"))
    );
}

#[cfg(unix)]
#[test]
fn markers_and_sources_cannot_escape_through_symlinks() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("Cargo.toml"), "").unwrap();
    std::fs::write(outside.path().join("outside.rs"), "fn main() {}").unwrap();
    let directory = workspace(&[("src/main.rs", "fn main() {}")]);
    std::os::unix::fs::symlink(
        outside.path().join("Cargo.toml"),
        directory.path().join("Cargo.toml"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("outside.rs"),
        directory.path().join("src/outside.rs"),
    )
    .unwrap();
    let detection = detect_workspace(directory.path(), &[], false, &tools(&["cargo"]));
    assert!(!detection.languages.iter().any(|value| value == "rust"));
    assert!(detection.checkers.is_empty());
    let directory = workspace(&[("Cargo.toml", ""), ("src/main.rs", "fn main() {}")]);
    let inputs = language_inputs(directory.path(), "rust");
    assert_eq!(inputs, ["Cargo.toml", "src/main.rs"]);
}

#[test]
fn source_inputs_are_sorted_and_bounded() {
    let mut files = vec![("Cargo.toml", "")];
    let names = (0..200)
        .map(|index| format!("src/file_{index:03}.rs"))
        .collect::<Vec<_>>();
    for name in &names {
        files.push((name.as_str(), ""));
    }
    let directory = workspace(&files);
    let inputs = language_inputs(directory.path(), "rust");
    assert_eq!(inputs.len(), AUTO_INPUT_LIMIT);
    assert_eq!(inputs[0], "Cargo.toml");
    let mut sorted = inputs.clone();
    sorted.sort();
    assert_eq!(inputs, sorted);
    assert!(inputs.iter().all(|path| !path.contains("..")));
}

async fn detection_setup(
    files: &[(&str, &str)],
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<dyn ExecutionEnvironment>,
    Manager,
    Checks,
) {
    let work = workspace(files);
    let state = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: work.path().into(),
        tools: vec!["checks".into(), "jobs".into(), "bash".into()],
        mode: Mode::Act,
        ..Default::default()
    };
    assert!(config.validate().is_ok());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: work.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let manager = Manager::open(state.path().into(), "session", env.clone()).unwrap();
    let checks = Checks::new(config, manager.handle());
    (work, state, env, manager, checks)
}

#[tokio::test]
async fn detect_action_reports_languages_without_scheduling_jobs() {
    let (_work, _state, env, manager, checks) = detection_setup(&[("Cargo.toml", "")]).await;
    let output = checks
        .execute(
            json!({"action":"detect"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let detection: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(detection["languages"], json!(["rust"]));
    assert!(checks.jobs.list("session").await.unwrap().is_empty());
    let status = checks
        .execute(
            json!({"action":"status"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["languages"], json!(["rust"]));
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_detected_check_fails_closed() {
    let (_work, _state, env, manager, checks) =
        detection_setup(&[("README.md", "no project markers")]).await;
    assert!(
        checks
            .execute(
                json!({"action":"run","name":"rust-test"}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(checks.jobs.list("session").await.unwrap().is_empty());
    manager.shutdown().await.unwrap();
    env.shutdown().await.unwrap();
}
