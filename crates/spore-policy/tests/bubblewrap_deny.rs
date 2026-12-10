//! PERM-04: the sandbox masks every path on the hard denial lists.
use spore_policy::deny_paths::DenyPaths;
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

/// A temporary home that does not lie below `/tmp`. The sandbox mounts the home
/// at its own path and refuses a home below a directory that it builds itself.
/// The directory sits in the ignored build tree of the project.
fn home_directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("home-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
}

fn backend() -> spore_policy::bubblewrap::BubblewrapBackend {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
}

async fn create(
    profile: ExecutionProfile,
) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    match backend().create(profile).await {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this security gate: {error:?}"),
    }
}

async fn shell(
    environment: &dyn spore_policy::ExecutionEnvironment,
    command: &str,
) -> spore_policy::ExecutionOutput {
    environment
        .execute(
            Operation::Shell {
                command: command.into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

fn profile(workspace: &std::path::Path, home: &std::path::Path) -> ExecutionProfile {
    ExecutionProfile {
        workspace: workspace.into(),
        read_only_home: true,
        deny_paths: DenyPaths::default(),
        deny_home: Some(home.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn e1_a_program_cannot_open_the_ssh_key_inside_the_sandbox() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
    std::fs::write(home.path().join(".ssh/id_rsa"), "PRIVATE-KEY-CONTENT").unwrap();
    std::fs::write(root.path().join("open.txt"), "open").unwrap();
    let environment = create(profile(root.path(), home.path())).await;
    // The key sits at the real home path. A program that opens it must fail.
    let output = shell(
        environment.as_ref(),
        &format!(
            "python3 -c \"import os; open(os.path.join('{}', '.ssh', 'id_' + 'rsa')).read()\" 2>/dev/null || echo blocked",
            home.path().display()
        ),
    )
    .await;
    assert_eq!(output.stdout.trim(), "blocked", "{output:?}");
    // The unrelated file stays readable, so the mask is targeted.
    let output = shell(environment.as_ref(), "cat open.txt").await;
    assert_eq!(output.stdout.trim(), "open");
}

#[tokio::test]
async fn e2_a_denied_workspace_file_is_masked_and_the_rest_stays_writable() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    std::fs::write(root.path().join("notes.txt"), "DENIED-NOTES").unwrap();
    std::fs::write(root.path().join("open.txt"), "open").unwrap();
    let config = DenyPaths {
        deny_read: vec!["**/notes.txt".into()],
        deny_write: Vec::new(),
        allow_exceptions: Vec::new(),
        writable_roots: Vec::new(),
    };
    let environment = create(ExecutionProfile {
        deny_paths: config,
        deny_home: Some(home.path().into()),
        ..profile(root.path(), home.path())
    })
    .await;
    let output = shell(
        environment.as_ref(),
        "cat notes.txt 2>/dev/null || echo masked",
    )
    .await;
    assert_eq!(output.stdout.trim(), "masked", "{output:?}");
    let output = shell(
        environment.as_ref(),
        "printf created > fresh.txt && cat fresh.txt",
    )
    .await;
    assert_eq!(output.stdout.trim(), "created", "the rest stays writable");
}

#[tokio::test]
async fn e3_e4_a_missing_path_adds_no_mount_and_a_denied_directory_is_empty() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    std::fs::create_dir_all(home.path().join(".aws")).unwrap();
    std::fs::write(home.path().join(".aws/credentials"), "aws secret").unwrap();
    // `.ssh` does not exist in this home, so its pattern adds no mount.
    let environment = create(profile(root.path(), home.path())).await;
    let output = shell(
        environment.as_ref(),
        &format!(
            "test ! -e {h}/.ssh && test -z \"$(ls -A {h}/.aws)\" && echo ok",
            h = home.path().display()
        ),
    )
    .await;
    assert_eq!(output.stdout.trim(), "ok", "{output:?}");
}

#[tokio::test]
async fn e5_a_denied_path_under_an_extra_root_is_masked() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    let extra = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(extra.path().join("private")).unwrap();
    std::fs::write(extra.path().join("private/key.pem"), "PEM").unwrap();
    std::fs::write(extra.path().join("open.md"), "open").unwrap();
    let environment = create(ExecutionProfile {
        read_only_roots: vec![extra.path().into()],
        ..profile(root.path(), home.path())
    })
    .await;
    // A masked file loses its bytes: the read fails or returns nothing.
    let masked = shell(
        environment.as_ref(),
        "cat /references/0/private/key.pem 2>&1 | head -c 100",
    )
    .await;
    assert!(
        !masked.stdout.contains("PEM") && masked.stdout.to_lowercase().contains("denied")
            || masked.stdout.trim().is_empty(),
        "{masked:?}"
    );
    let open = shell(environment.as_ref(), "cat /references/0/open.md").await;
    assert_eq!(open.stdout.trim(), "open");
}

#[tokio::test]
async fn e7_more_than_the_mask_limit_fails_with_a_named_error() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    for index in 0..300 {
        std::fs::write(root.path().join(format!("k{index}.pem")), "pem").unwrap();
    }
    let config = DenyPaths {
        deny_read: vec!["**/*.pem".into()],
        deny_write: Vec::new(),
        allow_exceptions: Vec::new(),
        writable_roots: Vec::new(),
    };
    let error = backend()
        .create(ExecutionProfile {
            deny_paths: config,
            deny_home: Some(home.path().into()),
            ..profile(root.path(), home.path())
        })
        .await
        .err()
        .expect("an oversized mask list is refused");
    let text = format!("{error:?}");
    assert!(text.contains("deny-path masks exceed"), "{text}");
}

#[tokio::test]
async fn e8_a_deny_write_path_stays_readable_and_refuses_a_write() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    std::fs::create_dir_all(home.path().join(".spore")).unwrap();
    std::fs::write(
        home.path().join(".spore/path-permissions.json"),
        "{\"version\":1}",
    )
    .unwrap();
    let environment = create(profile(root.path(), home.path())).await;
    let output = shell(
        environment.as_ref(),
        &format!(
            "cat {h}/.spore/path-permissions.json && (printf x > {h}/.spore/path-permissions.json 2>/dev/null || echo readonly)",
            h = home.path().display()
        ),
    )
    .await;
    let text = output.stdout.trim();
    assert!(text.contains("version"), "{text}");
    assert!(text.ends_with("readonly"), "{text}");
}

#[tokio::test]
async fn e6_a_file_created_after_the_environment_is_not_masked_until_a_new_one_starts() {
    let root = tempfile::tempdir().unwrap();
    let home = home_directory();
    let config = DenyPaths {
        deny_read: vec!["**/late.txt".into()],
        deny_write: Vec::new(),
        allow_exceptions: Vec::new(),
        writable_roots: Vec::new(),
    };
    let build = async || {
        let backend = backend();
        backend
            .create(ExecutionProfile {
                deny_paths: config.clone(),
                deny_home: Some(home.path().into()),
                ..profile(root.path(), home.path())
            })
            .await
    };
    let environment = build().await.unwrap();
    std::fs::write(root.path().join("late.txt"), "LATE-SECRET").unwrap();
    // LIMIT: the mask list is built once per environment. A file created after
    // that is visible until the next environment starts.
    let output = shell(environment.as_ref(), "cat late.txt").await;
    assert_eq!(output.stdout.trim(), "LATE-SECRET", "the recorded limit");

    let fresh = build().await.unwrap();
    let output = shell(fresh.as_ref(), "cat late.txt 2>&1 || echo masked").await;
    assert!(
        !output.stdout.contains("LATE-SECRET"),
        "a new environment masks it: {output:?}"
    );
}
