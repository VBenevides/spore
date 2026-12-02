use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn private_directory(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn server(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_spore-server"));
    command
        .env("HOME", home)
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME");
    command
}

fn run(mut command: Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn a_fresh_home_uses_dot_spore() {
    let home = tempfile::tempdir().unwrap();
    run({
        let mut command = server(home.path());
        command.args(["goal", "status", "--session", "state-fixture"]);
        command
    });
    let state = home.path().join(".spore");
    assert!(state.is_dir());
    assert!(
        !home
            .path()
            .join(".local")
            .join("share")
            .join("spore")
            .exists()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o077,
            0
        );
    }
}

#[test]
fn an_existing_legacy_directory_is_used_in_place() {
    let home = tempfile::tempdir().unwrap();
    let legacy = private_directory(&home.path().join(".local").join("share"), "spore");
    run({
        let mut command = server(home.path());
        command.args(["goal", "status", "--session", "state-fixture"]);
        command
    });
    assert!(legacy.is_dir());
    assert!(!home.path().join(".spore").exists());
}

#[test]
fn xdg_data_home_is_used_before_the_home_legacy_fallback() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let xdg_state = private_directory(xdg.path(), "spore");
    let legacy = private_directory(&home.path().join(".local").join("share"), "spore");
    run({
        let mut command = server(home.path());
        command.env("XDG_DATA_HOME", xdg.path());
        command.args(["goal", "start", "use xdg", "--session", "state-fixture"]);
        command
    });
    assert!(xdg_state.join("goals").join("state-fixture.json").is_file());
    assert!(!legacy.join("goals").join("state-fixture.json").exists());
    assert!(!home.path().join(".spore").exists());
}

#[test]
fn dot_spore_wins_when_new_and_legacy_directories_both_exist() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let preferred = private_directory(home.path(), ".spore");
    let legacy = private_directory(&home.path().join(".local").join("share"), "spore");
    let xdg_state = private_directory(xdg.path(), "spore");
    run({
        let mut command = server(home.path());
        command.env("XDG_DATA_HOME", xdg.path());
        command.args([
            "goal",
            "start",
            "use preferred",
            "--session",
            "state-fixture",
        ]);
        command
    });
    assert!(preferred.join("goals").join("state-fixture.json").is_file());
    assert!(!legacy.join("goals").join("state-fixture.json").exists());
    assert!(!xdg_state.join("goals").join("state-fixture.json").exists());
}

#[test]
fn the_environment_override_is_used_when_no_flag_is_given() {
    let home = tempfile::tempdir().unwrap();
    let override_state = home.path().join("override-state");
    run({
        let mut command = server(home.path());
        command.env("SPORE_STATE_DIR", &override_state);
        command.args(["goal", "status", "--session", "state-fixture"]);
        command
    });
    assert!(override_state.is_dir());
    assert!(!home.path().join(".spore").exists());
}

#[test]
fn the_cli_state_directory_wins_over_environment_and_discovery() {
    let home = tempfile::tempdir().unwrap();
    let override_state = home.path().join("environment-state");
    let explicit = home.path().join("cli-state");
    private_directory(home.path(), ".spore");
    private_directory(&home.path().join(".local").join("share"), "spore");
    run({
        let mut command = server(home.path());
        command.env("SPORE_STATE_DIR", &override_state);
        command.args([
            "goal",
            "start",
            "use cli",
            "--session",
            "state-fixture",
            "--state-dir",
        ]);
        command.arg(&explicit);
        command
    });
    assert!(explicit.join("goals").join("state-fixture.json").is_file());
    assert!(!override_state.exists());
    assert!(
        !home
            .path()
            .join(".spore")
            .join("goals")
            .join("state-fixture.json")
            .exists()
    );
    assert!(
        !home
            .path()
            .join(".local")
            .join("share")
            .join("spore")
            .join("goals")
            .join("state-fixture.json")
            .exists()
    );
}
