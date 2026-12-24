use spore_harness::config::Config;
use spore_policy::deny_paths::{Access, DenyMatcher, DenyPaths, MAX_ROWS, Verdict};
use std::path::Path;

fn config(root: &Path) -> Config {
    Config {
        state_dir: root.to_path_buf(),
        ..Config::default()
    }
}

fn save(root: &Path, paths: &DenyPaths) {
    let file = root.join("path-permissions.json");
    let mut saved = serde_json::to_value(paths).unwrap();
    saved["version"] = serde_json::json!(1);
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn assert_protected(root: &Path, paths: &DenyPaths) {
    paths.validate().unwrap();
    let matcher = DenyMatcher::new(paths, root).unwrap();
    for name in [
        "auth/token",
        "auth.json",
        "auth.lock",
        "agents/agent-test/key",
    ] {
        for access in [Access::Read, Access::Write] {
            assert!(
                matches!(
                    matcher.check(&root.join(name), access),
                    Verdict::Denied { .. }
                ),
                "{name} {access:?}"
            );
        }
    }
    for name in [
        "approval-grants.json",
        "approval-policy.json",
        "approval-profile.jsonl",
        "path-permissions.json",
    ] {
        assert!(matches!(
            matcher.check(&root.join(name), Access::Write),
            Verdict::Denied { .. }
        ));
    }
}

#[test]
fn full_and_oversized_saved_lists_never_drop_state_protections() {
    for count in [31, MAX_ROWS, MAX_ROWS + 1] {
        for read_list in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut paths = DenyPaths::empty();
            let rows = (0..count).map(|i| format!("/private-{i}/**")).collect();
            if read_list {
                paths.deny_read = rows;
            } else {
                paths.deny_write = rows;
            }
            save(root.path(), &paths);
            let (effective, notice) = config(root.path()).deny_paths();
            assert!(notice.as_deref().unwrap().contains("built-in defaults"));
            assert_protected(root.path(), &effective);
        }
    }
}

#[test]
fn duplicate_user_and_mandatory_rows_do_not_exhaust_capacity() {
    let root = tempfile::tempdir().unwrap();
    let mut paths = DenyPaths::empty();
    paths.deny_read = vec![format!("{}/auth/**", root.path().display()); MAX_ROWS];
    paths.deny_write = vec![format!("{}/path-permissions.json", root.path().display()); MAX_ROWS];
    save(root.path(), &paths);
    let (effective, notice) = config(root.path()).deny_paths();
    assert!(notice.is_none(), "{notice:?}");
    assert_eq!(effective.deny_read.len(), 4);
    assert_eq!(effective.deny_write.len(), 4);
    assert_protected(root.path(), &effective);
}

#[test]
fn invalid_saved_policy_keeps_the_safe_default_effective_policy() {
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path());
    let (before, notice) = cfg.deny_paths();
    assert!(notice.is_none());
    assert_protected(root.path(), &before);
    let mut invalid = DenyPaths::empty();
    invalid.deny_read.push("[".into());
    save(root.path(), &invalid);
    let (after, notice) = cfg.deny_paths();
    assert_eq!(after, before);
    assert!(notice.unwrap().contains("built-in defaults"));
    assert_protected(root.path(), &after);
}
