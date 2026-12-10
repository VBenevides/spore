//! The sandbox home: `~` names the mounted home, and a writable root below the
//! host home is writable through `~` in both home modes.
use spore_policy::deny_paths::DenyPaths;
use spore_policy::{ExecutionBackend, ExecutionEnvironment, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

struct Fixture {
    _home: tempfile::TempDir,
    home: std::path::PathBuf,
    projects: std::path::PathBuf,
    workspace: std::path::PathBuf,
}

fn fixture() -> Fixture {
    // The sandbox mounts the home at its own path and refuses one below `/tmp`.
    let home = tempfile::Builder::new()
        .prefix("home-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let projects = home.path().join("Projects");
    let workspace = projects.join("app");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(home.path().join("visible.txt"), "home file").unwrap();
    std::fs::write(projects.join("sibling.txt"), "sibling").unwrap();
    Fixture {
        home: home.path().to_path_buf(),
        projects,
        workspace,
        _home: home,
    }
}

async fn environment(
    fixture: &Fixture,
    read_only_home: bool,
) -> std::sync::Arc<dyn ExecutionEnvironment> {
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    backend
        .create(ExecutionProfile {
            workspace: fixture.workspace.clone(),
            writable_roots: vec![fixture.projects.clone()],
            read_only_home,
            deny_paths: DenyPaths::empty(),
            deny_home: Some(fixture.home.clone()),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap must work for this test")
}

async fn shell(
    environment: &dyn ExecutionEnvironment,
    command: &str,
) -> spore_policy::ExecutionOutput {
    environment
        .execute(
            Operation::Shell {
                command: command.into(),
                timeout_ms: 10_000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn the_read_only_home_is_the_shell_home_and_stays_read_only() {
    let fixture = fixture();
    let environment = environment(&fixture, true).await;
    let output = shell(
        environment.as_ref(),
        "echo HOME=$HOME; cat ~/visible.txt; printf no > ~/stray.txt 2>/dev/null; echo write=$?",
    )
    .await;
    let stdout = output.stdout;
    assert!(
        stdout.contains(&format!("HOME={}", fixture.home.display())),
        "HOME names the real home path: {stdout}"
    );
    assert!(
        stdout.contains("home file"),
        "`~` reads the mounted home: {stdout}"
    );
    assert!(
        stdout.contains("write=1"),
        "a write outside a writable root fails: {stdout}"
    );
    assert!(
        !fixture.home.join("stray.txt").exists(),
        "the read-only home is never written"
    );
}

#[tokio::test]
async fn a_writable_root_below_the_home_accepts_a_tilde_write() {
    let fixture = fixture();
    let environment = environment(&fixture, true).await;
    let output = shell(
        environment.as_ref(),
        "printf ok > ~/Projects/tilde.txt && printf ok > /workspace/inside.txt && echo done",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert!(output.stdout.contains("done"), "{output:?}");
    assert!(
        fixture.projects.join("tilde.txt").is_file(),
        "the host directory holds the file written through `~`"
    );
    assert!(
        fixture.workspace.join("inside.txt").is_file(),
        "the workspace stays writable"
    );
}

#[tokio::test]
async fn without_the_read_only_home_a_tilde_root_still_writes() {
    let fixture = fixture();
    let environment = environment(&fixture, false).await;
    let output = shell(
        environment.as_ref(),
        "echo HOME=$HOME; printf ok > ~/Projects/private.txt && echo done",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert!(output.stdout.contains("HOME=/output/home"), "{output:?}");
    assert!(output.stdout.contains("done"), "{output:?}");
    assert!(
        fixture.projects.join("private.txt").is_file(),
        "the private home still reaches the writable root"
    );
}

#[tokio::test]
async fn the_tilde_mount_keeps_the_git_masks_of_the_root() {
    let fixture = fixture();
    std::fs::create_dir_all(fixture.projects.join(".git/hooks")).unwrap();
    std::fs::write(fixture.projects.join(".git/config"), "[core]\n").unwrap();
    let environment = environment(&fixture, true).await;
    let output = shell(
        environment.as_ref(),
        "cat ~/Projects/.git/config 2>/dev/null; echo read=$?; printf x > ~/Projects/.git/config 2>/dev/null; echo write=$?; printf ok > ~/Projects/plain.txt && echo plain",
    )
    .await;
    let stdout = output.stdout;
    assert!(
        stdout.contains("read=1"),
        "the git config stays hidden: {stdout}"
    );
    assert!(
        stdout.contains("write=1"),
        "the git config stays read-only: {stdout}"
    );
    assert!(
        stdout.contains("plain"),
        "the rest of the root writes: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.projects.join(".git/config")).unwrap(),
        "[core]\n",
        "the host git config keeps its bytes"
    );
}

#[tokio::test]
async fn a_read_only_root_reads_by_its_host_path_and_refuses_writes() {
    let fixture = fixture();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("notes.txt"), "other project").unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = backend
        .create(ExecutionProfile {
            workspace: fixture.workspace.clone(),
            read_only_roots: vec![other.path().into()],
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap must work for this test");
    let path = other.path().display();
    let output = shell(
        environment.as_ref(),
        &format!("cat {path}/notes.txt; printf x > {path}/new.txt 2>/dev/null; echo write=$?"),
    )
    .await;
    let stdout = output.stdout;
    assert!(stdout.contains("other project"), "{stdout}");
    assert!(
        stdout.contains("write=1"),
        "a read-only root refuses writes: {stdout}"
    );
}

#[tokio::test]
async fn a_read_only_root_above_the_workspace_keeps_the_workspace_writable() {
    let fixture = fixture();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = backend
        .create(ExecutionProfile {
            workspace: fixture.workspace.clone(),
            read_only_roots: vec![fixture.projects.clone()],
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap must work for this test");
    let output = shell(
        environment.as_ref(),
        "printf ok > /workspace/kept.txt && echo wrote",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert!(fixture.workspace.join("kept.txt").is_file());
}

#[tokio::test]
async fn the_host_path_of_a_writable_root_keeps_working() {
    let fixture = fixture();
    let environment = environment(&fixture, true).await;
    let output = shell(
        environment.as_ref(),
        &format!(
            "printf ok > {}/host-path.txt && echo done",
            fixture.projects.display()
        ),
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert!(fixture.projects.join("host-path.txt").is_file());
}
