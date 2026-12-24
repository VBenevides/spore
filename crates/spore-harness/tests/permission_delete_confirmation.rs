use spore_harness::path_permissions::{self, Action, List as StoredList};
use spore_protocol::Command;
use spore_tui::commands::permissions::{List, Prompt, State};

#[test]
fn widening_classification_preserves_existing_edit_contracts() {
    for list in List::ALL {
        for action in ["add", "update", "delete", "reset"] {
            let expected = matches!(
                (list, action),
                (List::WritableRoots, "add" | "update")
                    | (List::DenyRead | List::DenyWrite, "delete")
            );
            assert_eq!(
                State::widens_access(list, action),
                expected,
                "{list:?} {action}"
            );
        }
    }
}

#[test]
fn write_denial_deletion_requires_second_confirmation_before_persisting() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path_permissions::edit(
        root.path(),
        StoredList::DenyWrite,
        Action::Add,
        None,
        Some("/synthetic-private/**"),
    )
    .unwrap();
    let before = std::fs::read(path_permissions::file_path(root.path())).unwrap();
    let paths = path_permissions::current(root.path());
    let index = paths.deny_write.len() - 1;
    let mut menu = State::from_result(&serde_json::to_value(paths).unwrap());
    menu.next_section();
    for _ in 0..index {
        menu.down();
    }
    assert_eq!(menu.current_list(), List::DenyWrite);
    assert_eq!(menu.current_row(), Some("/synthetic-private/**"));
    menu.begin_delete();
    assert!(menu.confirm_delete().is_none());
    assert!(matches!(menu.prompt, Prompt::ConfirmWiden { .. }));
    assert_eq!(
        std::fs::read(path_permissions::file_path(root.path())).unwrap(),
        before
    );
    menu.cancel_prompt();
    assert!(menu.confirm_widen().is_none());
    assert_eq!(
        std::fs::read(path_permissions::file_path(root.path())).unwrap(),
        before
    );
    assert_eq!(menu.current_row(), Some("/synthetic-private/**"));
    menu.begin_delete();
    assert!(menu.confirm_delete().is_none());
    let Command::PermissionEdit {
        list,
        action,
        index: command_index,
        ..
    } = menu.confirm_widen().unwrap()
    else {
        panic!("expected permission edit")
    };
    assert_eq!(
        (list.as_str(), action.as_str(), command_index),
        ("deny_write", "delete", Some(index))
    );
    path_permissions::edit(
        root.path(),
        StoredList::DenyWrite,
        Action::Delete,
        command_index,
        None,
    )
    .unwrap();
    let after = path_permissions::current(root.path());
    assert!(
        !after
            .deny_write
            .iter()
            .any(|row| row == "/synthetic-private/**")
    );
    assert_ne!(
        std::fs::read(path_permissions::file_path(root.path())).unwrap(),
        before
    );
}
