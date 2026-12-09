//! PERM-07: the four lists behind the settings submenu.
use spore_harness::path_permissions::{Action, List, current, edit, file_path, warning};
use spore_policy::deny_paths::DenyPaths;

fn state() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

#[test]
fn e1_a_new_install_shows_every_default_row() {
    let dir = state();
    let paths = current(dir.path());
    assert_eq!(paths, DenyPaths::default());
    assert!(paths.deny_read.contains(&"**/.env".to_string()));
    assert_eq!(
        paths.allow_exceptions,
        vec!["**/.env.example".to_string(), "**/.env.sample".to_string()]
    );
    assert!(paths.writable_roots.is_empty());
}

#[test]
fn e2_a_default_row_can_be_edited_and_deleted_and_reset_restores_once() {
    let dir = state();
    let index = current(dir.path())
        .deny_read
        .iter()
        .position(|row| row == "~/.ssh/**")
        .unwrap();
    edit(
        dir.path(),
        List::DenyRead,
        Action::Update,
        Some(index),
        Some("~/.ssh-keys/**"),
    )
    .unwrap();
    assert!(
        !current(dir.path())
            .deny_read
            .contains(&"~/.ssh/**".to_string())
    );
    assert!(
        current(dir.path())
            .deny_read
            .contains(&"~/.ssh-keys/**".to_string())
    );
    edit(
        dir.path(),
        List::DenyRead,
        Action::Delete,
        Some(index),
        None,
    )
    .unwrap();
    assert!(
        !current(dir.path())
            .deny_read
            .contains(&"~/.ssh-keys/**".to_string())
    );
    edit(dir.path(), List::DenyRead, Action::Reset, None, None).unwrap();
    let restored = current(dir.path());
    assert_eq!(restored, DenyPaths::default());
    let occurrences = restored
        .deny_read
        .iter()
        .filter(|row| *row == "~/.ssh/**")
        .count();
    assert_eq!(occurrences, 1, "reset adds each default row once");
}

#[test]
fn e3_e4_an_empty_or_duplicate_row_is_refused_and_the_file_is_unchanged() {
    let dir = state();
    let before = current(dir.path());
    for value in ["", "   ", " ~/.ssh/**"] {
        let error = edit(dir.path(), List::DenyRead, Action::Add, None, Some(value)).unwrap_err();
        assert!(
            error.contains("empty") || error.contains("spaces"),
            "{value:?}: {error}"
        );
    }
    let error = edit(
        dir.path(),
        List::DenyRead,
        Action::Add,
        None,
        Some("~/.ssh/**"),
    )
    .unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(current(dir.path()), before, "no partial file");
    // Nothing was created either: the refusals happen before the save.
    assert!(!file_path(dir.path()).exists());
}

#[test]
fn e5_an_invalid_pattern_or_a_refused_root_is_refused_with_the_load_text() {
    let dir = state();
    let error = edit(dir.path(), List::DenyRead, Action::Add, None, Some("[")).unwrap_err();
    assert!(error.contains("invalid"), "{error}");
    let error = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some("relative/path"),
    )
    .unwrap_err();
    assert!(error.contains("absolute"), "{error}");
    let error = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some("/"),
    )
    .unwrap_err();
    assert!(error.contains("refused"), "{error}");
    let error = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some("/does/not/exist"),
    )
    .unwrap_err();
    assert!(error.contains("existing directory"), "{error}");
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap();
    let error = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some(&home.to_string_lossy()),
    )
    .unwrap_err();
    assert!(error.contains("whole home"), "{error}");
    // A typed `~/` row is expanded and stored as the absolute path.
    let project = home.join("spore-tilde-root");
    std::fs::create_dir_all(&project).unwrap();
    let paths = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some("~/spore-tilde-root"),
    )
    .expect("a typed tilde root is accepted");
    assert_eq!(
        paths.writable_roots,
        vec![project.display().to_string()],
        "the row stores the absolute path"
    );
    let error = edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some("~/spore-missing-root"),
    )
    .unwrap_err();
    assert!(error.contains("existing directory"), "{error}");
    std::fs::remove_dir_all(&project).unwrap();
}

#[test]
fn e8_an_empty_list_is_allowed_and_reported() {
    let dir = state();
    let rows = current(dir.path()).deny_read;
    for _ in 0..rows.len() {
        edit(dir.path(), List::DenyRead, Action::Delete, Some(0), None).unwrap();
    }
    let paths = current(dir.path());
    assert!(paths.deny_read.is_empty());
    let text = warning(&paths, List::DenyRead).unwrap();
    assert!(text.contains("no path is permanently denied"), "{text}");
}

#[test]
fn e11_a_list_above_32_rows_is_refused() {
    let dir = state();
    // The default list already holds rows, so fill up to the limit first.
    let mut index = 0;
    while current(dir.path()).allow_exceptions.len() < 32 {
        edit(
            dir.path(),
            List::AllowExceptions,
            Action::Add,
            None,
            Some(&format!("/row/{index}")),
        )
        .unwrap_or_else(|error| panic!("row {index}: {error}"));
        index += 1;
    }
    let error = edit(
        dir.path(),
        List::AllowExceptions,
        Action::Add,
        None,
        Some("/row/over"),
    )
    .unwrap_err();
    assert!(error.contains("maximum"), "{error}");
}

#[test]
fn e20_an_exception_with_no_deny_read_row_is_accepted_with_a_notice() {
    let dir = state();
    edit(
        dir.path(),
        List::AllowExceptions,
        Action::Add,
        None,
        Some("**/nothing-matches.txt"),
    )
    .unwrap();
    let paths = current(dir.path());
    let text = warning(&paths, List::AllowExceptions).unwrap_or_default();
    assert!(
        text.contains("no effect") || text.contains("no deny_read"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn e22_a_failed_save_reports_an_error_and_writes_no_partial_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = state();
    let before = current(dir.path());
    edit(
        dir.path(),
        List::DenyRead,
        Action::Add,
        None,
        Some("**/kept.txt"),
    )
    .unwrap();
    let with_row = current(dir.path());
    assert!(with_row.deny_read.contains(&"**/kept.txt".to_string()));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let error = edit(
        dir.path(),
        List::DenyRead,
        Action::Add,
        None,
        Some("**/other.txt"),
    );
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let after = current(dir.path());
    if let Err(error) = error {
        assert!(error.contains("not saved"), "{error}");
        assert_eq!(after, with_row, "the previous file stays intact");
    } else {
        // A privileged user can still write; the file must stay valid.
        assert!(after.deny_read.contains(&"**/other.txt".to_string()));
    }
    assert_ne!(before, with_row);
}

#[test]
fn a_writable_root_row_is_stored_with_the_other_lists() {
    let dir = state();
    let project = tempfile::tempdir().unwrap();
    let row = project.path().to_string_lossy().into_owned();
    edit(
        dir.path(),
        List::WritableRoots,
        Action::Add,
        None,
        Some(&row),
    )
    .unwrap();
    assert_eq!(current(dir.path()).writable_roots, vec![row]);
}

#[test]
fn an_unknown_list_name_is_refused() {
    assert!(List::parse("deny_everything").is_none());
    assert!(List::parse("deny_read").is_some());
    assert!(Action::parse("move").is_none());
    assert!(Action::parse("delete").is_some());
}
