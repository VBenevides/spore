use spore_harness::subagents::{ChangeKind, MAX_APPLY_FILES, SECRET_NAMES, Subagent};
use std::fs;

fn private_dir() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn workspace() -> tempfile::TempDir {
    let root = private_dir();
    fs::create_dir_all(root.path().join("src")).unwrap();
    fs::write(root.path().join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    fs::write(root.path().join("README.md"), "root\n").unwrap();
    for name in SECRET_NAMES.iter().take(4) {
        fs::write(root.path().join(name), "secret\n").unwrap();
    }
    root
}

#[test]
fn the_child_copy_excludes_secrets_and_records_base_digests() {
    let state = private_dir();
    let parent = workspace();
    let child = Subagent::prepare(state.path(), parent.path()).unwrap();
    assert!(child.id().starts_with("agent-"));
    assert!(child.workspace().join("src/lib.rs").is_file());
    assert!(child.workspace().join("README.md").is_file());
    for name in SECRET_NAMES.iter().take(4) {
        assert!(
            !child.workspace().join(name).exists(),
            "{name} must not be copied"
        );
    }
    assert_eq!(child.base().len(), 2);
    assert!(child.changed().unwrap().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(child.workspace())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    child.discard().unwrap();
}

#[test]
fn generated_and_ignored_content_does_not_exhaust_copy_limits_or_reach_apply() {
    let state = private_dir();
    let parent = workspace();
    fs::write(parent.path().join(".gitignore"), "cache/\n").unwrap();
    for name in ["target", "node_modules", ".agent-work", "cache"] {
        fs::create_dir(parent.path().join(name)).unwrap();
        let file = fs::File::create(parent.path().join(name).join("huge.bin")).unwrap();
        file.set_len(spore_harness::subagents::MAX_TOTAL_BYTES + 1)
            .unwrap();
    }
    fs::write(parent.path().join("src/untracked.rs"), "uncommitted input").unwrap();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    for name in ["target", "node_modules", ".agent-work", "cache"] {
        assert!(!child.workspace().join(name).exists(), "{name}");
    }
    assert_eq!(
        fs::read_to_string(child.workspace().join("src/untracked.rs")).unwrap(),
        "uncommitted input"
    );
    fs::create_dir(child.workspace().join("target")).unwrap();
    fs::write(
        child.workspace().join("target/child-output"),
        "build artifact",
    )
    .unwrap();
    fs::write(child.workspace().join("src/new.rs"), "reviewed change").unwrap();
    assert_eq!(child.changed().unwrap().len(), 1);
    assert_eq!(child.apply(parent.path()).unwrap().len(), 1);
    assert!(!parent.path().join("target/child-output").exists());
    assert_eq!(
        fs::metadata(parent.path().join("target/huge.bin"))
            .unwrap()
            .len(),
        spore_harness::subagents::MAX_TOTAL_BYTES + 1
    );
}

#[test]
fn ordinary_source_files_still_enforce_copy_limits() {
    let state = private_dir();
    let parent = workspace();
    let file = fs::File::create(parent.path().join("large-source.bin")).unwrap();
    file.set_len(spore_harness::subagents::MAX_TOTAL_BYTES + 1)
        .unwrap();
    assert!(
        Subagent::prepare(state.path(), parent.path())
            .err()
            .unwrap()
            .to_string()
            .contains("copy limits")
    );
}

#[test]
fn child_edits_reach_the_parent_only_through_apply() {
    let state = private_dir();
    let parent = workspace();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    fs::write(child.workspace().join("src/lib.rs"), "pub fn b() {}\n").unwrap();
    fs::write(child.workspace().join("src/new.rs"), "pub fn c() {}\n").unwrap();
    fs::remove_file(child.workspace().join("README.md")).unwrap();
    assert_eq!(
        fs::read_to_string(parent.path().join("src/lib.rs")).unwrap(),
        "pub fn a() {}\n"
    );
    let changes = child.changed().unwrap();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0].path, "README.md");
    assert_eq!(changes[0].kind, ChangeKind::Deleted);
    assert_eq!(changes[1].kind, ChangeKind::Modified);
    assert_eq!(changes[2].kind, ChangeKind::Added);
    let applied = child.apply(parent.path()).unwrap();
    assert_eq!(applied.len(), 3);
    assert_eq!(
        fs::read_to_string(parent.path().join("src/lib.rs")).unwrap(),
        "pub fn b() {}\n"
    );
    assert!(parent.path().join("src/new.rs").is_file());
    assert!(!parent.path().join("README.md").exists());
    // Seeds were never added to the parent.
    for name in SECRET_NAMES.iter().take(1) {
        assert_eq!(
            fs::read_to_string(parent.path().join(name)).unwrap(),
            "secret\n"
        );
    }
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(child.workspace().join("result.json")).unwrap()).unwrap();
    assert_eq!(record["version"], 1);
    assert_eq!(record["applied"].as_array().unwrap().len(), 3);
    // Repeating the apply is refused.
    assert!(child.apply(parent.path()).is_err());
}

#[test]
fn a_parent_edit_after_the_copy_refuses_the_whole_apply() {
    let state = private_dir();
    let parent = workspace();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    fs::write(child.workspace().join("src/lib.rs"), "child\n").unwrap();
    fs::write(child.workspace().join("src/extra.rs"), "child\n").unwrap();
    fs::write(parent.path().join("src/lib.rs"), "parent edit\n").unwrap();
    let error = child.apply(parent.path()).unwrap_err();
    assert!(error.to_string().contains("changed after"));
    // Nothing was written, including the file that had no conflict.
    assert!(!parent.path().join("src/extra.rs").exists());
    assert_eq!(
        fs::read_to_string(parent.path().join("src/lib.rs")).unwrap(),
        "parent edit\n"
    );
}

#[cfg(unix)]
#[test]
fn a_staging_failure_leaves_every_parent_file_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let state = private_dir();
    let parent = workspace();
    fs::create_dir(parent.path().join("sub")).unwrap();
    fs::write(parent.path().join("sub/b.txt"), "b\n").unwrap();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    fs::write(child.workspace().join("README.md"), "child readme\n").unwrap();
    fs::write(child.workspace().join("sub/b.txt"), "child b\n").unwrap();
    let entries = || fs::read_dir(parent.path()).unwrap().count();
    let before = entries();
    // README.md sorts first, so it stages before the blocked copy of sub/b.txt.
    fs::set_permissions(parent.path().join("sub"), fs::Permissions::from_mode(0o500)).unwrap();
    let error = child.apply(parent.path()).unwrap_err();
    fs::set_permissions(parent.path().join("sub"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    // The staged copy was removed and no rename reached the parent.
    assert_eq!(
        fs::read_to_string(parent.path().join("README.md")).unwrap(),
        "root\n"
    );
    assert_eq!(
        fs::read_to_string(parent.path().join("sub/b.txt")).unwrap(),
        "b\n"
    );
    assert_eq!(entries(), before);
}

#[test]
fn a_removed_or_new_parent_file_and_an_empty_result_are_refused() {
    let state = private_dir();
    let parent = workspace();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    assert!(child.apply(parent.path()).is_err(), "no changes");
    fs::write(child.workspace().join("README.md"), "child\n").unwrap();
    fs::remove_file(parent.path().join("README.md")).unwrap();
    assert!(child.apply(parent.path()).is_err());
    let mut fresh = Subagent::prepare(state.path(), parent.path()).unwrap();
    fs::write(fresh.workspace().join("src/extra.rs"), "child\n").unwrap();
    fs::write(parent.path().join("src/extra.rs"), "parent\n").unwrap();
    assert!(fresh.apply(parent.path()).is_err());
}

#[test]
fn changes_are_bounded_and_discard_removes_the_copy() {
    let state = private_dir();
    let parent = workspace();
    let mut child = Subagent::prepare(state.path(), parent.path()).unwrap();
    for index in 0..=MAX_APPLY_FILES {
        fs::write(
            child.workspace().join(format!("src/file-{index}.rs")),
            "child\n",
        )
        .unwrap();
    }
    let error = child.apply(parent.path()).unwrap_err();
    assert!(error.to_string().contains("more changes"));
    let root = child.workspace().to_path_buf();
    child.discard().unwrap();
    assert!(!root.exists());
    let cancelled = Subagent::prepare(state.path(), parent.path()).unwrap();
    let cancelled_root = cancelled.workspace().to_path_buf();
    cancelled.discard().unwrap();
    assert!(!cancelled_root.exists());
    // A removed copy reports instead of inventing a clean result.
    let stale = Subagent::prepare(state.path(), parent.path()).unwrap();
    fs::remove_dir_all(stale.workspace()).unwrap();
    assert!(stale.changed().is_err());
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_in_the_child_copy_is_refused() {
    let state = private_dir();
    let parent = workspace();
    let outside = private_dir();
    fs::write(outside.path().join("host.txt"), "host\n").unwrap();
    let child = Subagent::prepare(state.path(), parent.path()).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("host.txt"),
        child.workspace().join("link"),
    )
    .unwrap();
    assert!(child.changed().is_err());
    // A parent that already contains a symlink is not copied as a file.
    std::os::unix::fs::symlink(
        outside.path().join("host.txt"),
        parent.path().join("parent-link"),
    )
    .unwrap();
    let second = Subagent::prepare(state.path(), parent.path()).unwrap();
    assert!(!second.workspace().join("parent-link").exists());
}

mod retention {
    use super::*;
    use spore_harness::subagents::{RETENTION, sweep};
    use std::{collections::HashSet, time::SystemTime};

    fn seed(state: &std::path::Path, name: &str) -> std::path::PathBuf {
        let root = state.join("agents").join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "x").unwrap();
        root
    }
    const OLD: &str = "agent-00000000000000aa";
    const LIVE: &str = "agent-00000000000000bb";

    #[test]
    fn nothing_is_removed_before_seven_days_and_eligible_copies_go_at_seven() {
        let state = private_dir();
        let root = seed(state.path(), OLD);
        let now = SystemTime::now();
        let before = now + RETENTION - std::time::Duration::from_secs(60);
        assert!(
            sweep(state.path(), &HashSet::new(), before)
                .removed
                .is_empty()
        );
        assert!(root.exists());
        let at = now + RETENTION + std::time::Duration::from_secs(60);
        let report = sweep(state.path(), &HashSet::new(), at);
        assert_eq!(report.removed, vec![OLD.to_string()]);
        assert!(!root.exists());
    }

    #[test]
    fn protected_live_or_unapplied_copies_survive_and_restart_finds_orphans() {
        let state = private_dir();
        let live = seed(state.path(), LIVE);
        let orphan = seed(state.path(), OLD);
        let late = SystemTime::now() + RETENTION * 2;
        let protected = HashSet::from([LIVE.to_string()]);
        let report = sweep(state.path(), &protected, late);
        assert_eq!(report.removed, vec![OLD.to_string()]);
        assert!(live.exists());
        assert!(!orphan.exists());
    }

    #[test]
    fn malformed_names_and_symlinks_never_delete_outside_targets() {
        let state = private_dir();
        let outside = private_dir();
        fs::write(outside.path().join("keep"), "x").unwrap();
        let agents = state.path().join("agents");
        fs::create_dir_all(agents.join("not-an-agent")).unwrap();
        fs::write(agents.join("agent-zz"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), agents.join(OLD)).unwrap();
        // A symlink inside an eligible copy is not followed either.
        let copy = seed(state.path(), LIVE);
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), copy.join("link")).unwrap();
        let late = SystemTime::now() + RETENTION * 2;
        let report = sweep(state.path(), &HashSet::new(), late);
        assert_eq!(report.removed, vec![LIVE.to_string()]);
        assert!(agents.join("not-an-agent").exists());
        assert!(agents.join("agent-zz").exists());
        assert!(outside.path().join("keep").exists());
        #[cfg(unix)]
        assert!(agents.join(OLD).symlink_metadata().is_ok());
    }

    #[test]
    fn expired_evidence_is_removed_and_errors_do_not_stop_the_sweep() {
        let state = private_dir();
        let dir = state.path().join("delegation/session");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{OLD}.json")), "{}").unwrap();
        fs::write(dir.join(format!("{OLD}.jsonl")), "").unwrap();
        fs::write(dir.join("notes.txt"), "x").unwrap();
        let live_file = dir.join(format!("{LIVE}.json"));
        fs::write(&live_file, "{}").unwrap();
        let protected = HashSet::from([LIVE.to_string()]);
        let late = SystemTime::now() + RETENTION * 2;
        let report = sweep(state.path(), &protected, late);
        assert_eq!(report.removed.len(), 2);
        assert!(report.errors.is_empty());
        assert!(live_file.exists());
        assert!(dir.join("notes.txt").exists());
        // A missing state directory is not an error.
        let empty = private_dir();
        assert!(sweep(empty.path(), &HashSet::new(), late).errors.is_empty());
    }
}
