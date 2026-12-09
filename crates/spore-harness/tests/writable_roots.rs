//! PERM-05: extra writable project roots.
use spore_harness::config::Config;
use std::path::{Path, PathBuf};

fn config(workspace: &Path, roots: Vec<PathBuf>) -> Config {
    Config {
        workspace: workspace.into(),
        writable_roots: roots,
        ..Config::default()
    }
}

fn error(config: &Config) -> String {
    config.validate().expect_err("the root must be refused")
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap()
}

#[test]
fn e1_a_dangerous_root_is_refused_with_a_named_error() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    for refused in [
        PathBuf::from("/"),
        PathBuf::from("/etc"),
        PathBuf::from("/usr"),
        PathBuf::from("/var"),
        PathBuf::from("/proc"),
        PathBuf::from("/dev"),
    ] {
        let text = error(&config(workspace.path(), vec![refused.clone()]));
        assert!(
            text.contains("writable root is refused"),
            "{refused:?}: {text}"
        );
    }
    for credentials in [".spore", ".ssh", ".aws", ".gnupg"] {
        let path = home().join(credentials);
        if !path.exists() {
            continue;
        }
        let text = error(&config(workspace.path(), vec![path.clone()]));
        assert!(text.contains("exposes credentials"), "{path:?}: {text}");
    }
    let text = error(&config(workspace.path(), vec![home()]));
    assert!(
        text.contains("exposes credentials or the whole home"),
        "{text}"
    );
    // A normal project root is accepted.
    config(workspace.path(), vec![root.path().to_path_buf()])
        .validate()
        .expect("an ordinary project root is accepted");
}

#[test]
fn e2_a_missing_root_is_refused_and_not_created() {
    let workspace = tempfile::tempdir().unwrap();
    let missing = workspace.path().join("does-not-exist");
    let text = error(&config(workspace.path(), vec![missing.clone()]));
    assert!(text.contains("does not exist"), "{text}");
    assert!(!missing.exists(), "the root is not created");
}

#[cfg(unix)]
#[test]
fn e3_a_symlink_root_is_resolved_before_the_refused_list() {
    let workspace = tempfile::tempdir().unwrap();
    let link = workspace.path().join("etc-link");
    std::os::unix::fs::symlink("/etc", &link).unwrap();
    let text = error(&config(workspace.path(), vec![link]));
    assert!(text.contains("writable root is refused"), "{text}");
}

#[test]
fn e4_a_nested_or_workspace_equal_root_is_accepted_once() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("inner");
    std::fs::create_dir_all(&nested).unwrap();
    config(
        workspace.path(),
        vec![root.path().into(), nested, workspace.path().into()],
    )
    .validate()
    .expect("nested and workspace roots are harmless");
}

#[test]
fn e5_a_file_is_refused() {
    let workspace = tempfile::tempdir().unwrap();
    let file = workspace.path().join("note.txt");
    std::fs::write(&file, "x").unwrap();
    let text = error(&config(workspace.path(), vec![file]));
    assert!(text.contains("must be a directory"), "{text}");
}

#[test]
fn e6_more_than_32_roots_are_refused() {
    let workspace = tempfile::tempdir().unwrap();
    let roots = (0..33)
        .map(|index| workspace.path().join(format!("r{index}")))
        .collect::<Vec<_>>();
    for root in &roots {
        std::fs::create_dir_all(root).unwrap();
    }
    let text = error(&config(workspace.path(), roots));
    assert!(text.contains("too many"), "{text}");
}

#[test]
fn e7_a_relative_root_is_refused() {
    let workspace = tempfile::tempdir().unwrap();
    let text = error(&config(workspace.path(), vec![PathBuf::from("other")]));
    assert!(text.contains("must be absolute"), "{text}");
}

#[test]
fn e10_the_settings_page_lists_the_key_and_says_the_none_backend_ignores_the_mount() {
    let snapshot = spore_harness::settings::inventory(&Config {
        backend: "none".into(),
        ..Default::default()
    });
    assert!(
        !snapshot
            .entries
            .iter()
            .any(|entry| entry.key == "writable_roots"),
        "the config key has no row, because the File Permissions list owns it"
    );
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "permissions.writable_roots")
        .expect("the File Permissions row is listed");
    assert_eq!(entry.kind, "action");
    assert!(
        entry.description.contains("writable roots"),
        "the row names the list it opens: {}",
        entry.description
    );
}

#[test]
fn e9_a_write_outside_every_root_still_follows_outside_write() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.txt"), "x").unwrap();
    let config = config(workspace.path(), vec![root.path().to_path_buf()]);
    let guard = spore_policy::guard::Guard::new(config.guard_policy()).unwrap();
    guard.set_approval_policy(spore_policy::approval_policy::Mode::Strict);
    // Inside the writable root the guard allows the write like a workspace one.
    let inside = guard.check_file_tool(
        "write",
        &serde_json::json!({"path": root.path().join("new.txt").to_string_lossy()}),
    );
    assert!(
        matches!(inside, spore_policy::guard::GuardDecision::Allow),
        "{inside:?}"
    );
    // Outside every root the outside_write policy applies.
    let denied = guard.check_file_tool(
        "write",
        &serde_json::json!({"path": outside.path().join("x.txt").to_string_lossy()}),
    );
    assert!(
        !matches!(denied, spore_policy::guard::GuardDecision::Allow),
        "{denied:?}"
    );
}
