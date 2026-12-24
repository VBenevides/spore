//! SBX-01: each sandbox session gets a private `/tmp` on disk.
//!
//! `SPORE_SANDBOX_HOST_TMP` points the host base at a temporary directory, so
//! these tests never write below the real `/tmp`. The variable is process wide,
//! so the tests in this file run one at a time.
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn backend() -> spore_policy::bubblewrap::BubblewrapBackend {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
}

/// A state directory with `shell/<id>` as the session scratch root.
async fn create(
    host_tmp: &Path,
    state: &Path,
    id: &str,
) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    // SAFETY: the tests that call this hold `SERIAL`, so no other thread reads
    // or writes the environment while this changes it.
    unsafe { std::env::set_var(spore_policy::private_tmp::HOST_TMP_VARIABLE, host_tmp) };
    let workspace = tempfile::tempdir().unwrap();
    let profile = ExecutionProfile {
        workspace: workspace.keep(),
        scratch: Some(state.join("shell").join(id)),
        ..Default::default()
    };
    match backend().create(profile).await {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this test: {error:?}"),
    }
}

async fn shell(environment: &dyn spore_policy::ExecutionEnvironment, command: &str) -> String {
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
        .stdout
}

fn session_dir(host_tmp: &Path, id: &str) -> PathBuf {
    host_tmp.join("spore").join(format!("sandbox_{id}"))
}

#[tokio::test]
async fn e1_two_sessions_get_two_directories_and_never_see_each_other() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let first = create(host.path(), state.path(), "Aaaaaaaa").await;
    let second = create(host.path(), state.path(), "Bbbbbbbb").await;
    assert_eq!(
        shell(first.as_ref(), "printf one > /tmp/note && echo ok")
            .await
            .trim(),
        "ok"
    );
    assert_eq!(
        shell(second.as_ref(), "ls /tmp | grep -c '^note$'; true")
            .await
            .trim(),
        "0"
    );
    assert_eq!(
        std::fs::read_to_string(session_dir(host.path(), "Aaaaaaaa").join("note")).unwrap(),
        "one"
    );
    assert!(!session_dir(host.path(), "Bbbbbbbb").join("note").exists());
}

#[tokio::test]
async fn e7_the_sandbox_sees_only_its_directory_not_the_host_tmp() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(host.path().join("host-secret.txt"), "secret").unwrap();
    let environment = create(host.path(), state.path(), "Cccccccc").await;
    let listing = shell(environment.as_ref(), "ls -A /tmp").await;
    assert!(!listing.contains("host-secret.txt"), "{listing}");
    // `spore-output-*` is the output capture of the running command, which
    // the worker creates below `TMPDIR`. The base directory is not visible.
    assert!(
        !listing.lines().any(|line| line == "spore"),
        "the base is not visible: {listing}"
    );
    assert!(
        listing
            .lines()
            .all(|line| line == ".spore-owner" || line.starts_with("spore-output-")),
        "only the session directory is visible: {listing}"
    );
}

#[tokio::test]
async fn e8_a_file_written_through_tmpdir_is_there_for_the_next_command() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Dddddddd").await;
    assert_eq!(
        shell(environment.as_ref(), "echo $TMPDIR").await.trim(),
        "/tmp"
    );
    shell(environment.as_ref(), "printf kept > \"$TMPDIR/cache.bin\"").await;
    assert_eq!(
        shell(environment.as_ref(), "cat /tmp/cache.bin")
            .await
            .trim(),
        "kept"
    );
}

#[tokio::test]
async fn the_directory_is_private_and_survives_the_environment() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Eeeeeeee").await;
    shell(environment.as_ref(), "printf keep > /tmp/build.o").await;
    let directory = session_dir(host.path(), "Eeeeeeee");
    for path in [&directory, directory.parent().unwrap()] {
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", path.display());
    }
    drop(environment);
    // A sandbox switch must keep the files of a long build. SBX-07 removes the
    // directory after the session ends, not when one environment drops.
    assert_eq!(
        std::fs::read_to_string(directory.join("build.o")).unwrap(),
        "keep"
    );
}

#[tokio::test]
async fn a_second_environment_of_the_same_session_reuses_the_directory() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let first = create(host.path(), state.path(), "Ffffffff").await;
    shell(first.as_ref(), "printf shared > /tmp/shared.txt").await;
    drop(first);
    let second = create(host.path(), state.path(), "Ffffffff").await;
    assert_eq!(
        shell(second.as_ref(), "cat /tmp/shared.txt").await.trim(),
        "shared"
    );
}

#[tokio::test]
async fn e2_e3_a_wrong_owner_mode_or_link_stops_the_start_with_a_named_error() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), host.path().join("spore")).unwrap();
    // SAFETY: `SERIAL` is held.
    unsafe { std::env::set_var(spore_policy::private_tmp::HOST_TMP_VARIABLE, host.path()) };
    let workspace = tempfile::tempdir().unwrap();
    let error = match backend()
        .create(ExecutionProfile {
            workspace: workspace.keep(),
            scratch: Some(state.path().join("shell").join("Gggggggg")),
            ..Default::default()
        })
        .await
    {
        Ok(_) => panic!("a link in place of the base must stop the start"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert!(
        std::fs::read_dir(elsewhere.path())
            .unwrap()
            .next()
            .is_none(),
        "nothing was written through the link"
    );
}

#[tokio::test]
async fn e5_a_ram_host_tmp_moves_the_directory_below_the_state_directory() {
    let _guard = SERIAL.lock().await;
    // `/dev/shm` is a RAM filesystem on Linux. Skip with a named reason when
    // this host has none, because the case needs a real RAM mount.
    let shm = Path::new("/dev/shm");
    if spore_policy::private_tmp::filesystem_kind(shm) != spore_policy::private_tmp::Kind::Ram {
        eprintln!("skipping: this host has no writable RAM filesystem at /dev/shm");
        return;
    }
    let probe = tempfile::Builder::new()
        .prefix("spore-sbx01-")
        .tempdir_in(shm);
    let Ok(host) = probe else {
        eprintln!("skipping: /dev/shm is not writable");
        return;
    };
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Hhhhhhhh").await;
    shell(environment.as_ref(), "printf big > /tmp/artifact").await;
    let in_state = state
        .path()
        .join("shell")
        .join("tmp")
        .join("sandbox_Hhhhhhhh");
    assert_eq!(
        std::fs::read_to_string(in_state.join("artifact")).unwrap(),
        "big",
        "the data went to the disk below the state directory"
    );
    assert!(
        !host.path().join("spore").exists(),
        "nothing was written in the RAM filesystem"
    );
}
