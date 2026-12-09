use spore_tui::{
    commands::{Interaction, Mode},
    persistable_composer,
    persistence::{
        FILE_NAME, MAX_FILE_BYTES, MAX_HISTORY, MAX_HISTORY_BYTES, MAX_HISTORY_ENTRY_BYTES,
        Persistence, StateSearch, VERSION, workspace_key,
    },
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn private_dir(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

#[cfg(unix)]
fn write_private(path: &Path, contents: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[cfg(not(unix))]
fn write_private(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
}

fn setup() -> (TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = private_dir(root.path(), "state");
    let workspace = private_dir(root.path(), "workspace");
    (root, state, workspace)
}

fn file_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn history_and_draft_round_trip_after_reload() {
    let (_root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    assert!(persistence.is_enabled());
    assert_eq!(
        persistence.path(),
        Some(state.join(FILE_NAME).as_path()),
        "composer state uses the documented file name"
    );

    persistence.set_workspace(&workspace);
    assert!(persistence.set_session("SessionAAA"));
    persistence.remember("first prompt");
    persistence.remember("first prompt");
    persistence.remember("second prompt");
    persistence.save_draft("unfinished thought").unwrap();

    let document: serde_json::Value =
        serde_json::from_str(&file_text(&state.join(FILE_NAME))).unwrap();
    assert_eq!(document["version"], VERSION);
    assert_eq!(
        document["history"]["SessionAAA"],
        serde_json::json!(["first prompt", "second prompt"])
    );
    assert_eq!(
        document["drafts"][workspace_key(&workspace)],
        "unfinished thought"
    );

    let mut reloaded = Persistence::load_at(&state);
    assert!(reloaded.history().is_empty(), "no session is selected yet");
    assert!(reloaded.set_session("SessionAAA"));
    assert_eq!(
        reloaded.history(),
        ["first prompt".to_owned(), "second prompt".to_owned()]
    );
    assert_eq!(
        reloaded.set_workspace(&workspace).as_deref(),
        Some("unfinished thought")
    );
}

#[test]
fn a_successful_submission_clears_the_draft_and_remembers_the_prompt() {
    let (_root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_workspace(&workspace);
    persistence.set_session("SessionAAA");
    persistence.save_draft("half-written prompt").unwrap();

    persistence.remember("sent prompt");
    persistence.clear_draft().unwrap();
    assert_eq!(persistence.draft(), None);

    let mut reloaded = Persistence::load_at(&state);
    reloaded.set_session("SessionAAA");
    assert_eq!(reloaded.history(), ["sent prompt".to_owned()]);
    assert_eq!(reloaded.set_workspace(&workspace), None);
    let document: serde_json::Value =
        serde_json::from_str(&file_text(&state.join(FILE_NAME))).unwrap();
    assert_eq!(document["drafts"], serde_json::json!({}));
}

#[test]
fn history_is_capped_deduplicated_and_bounded() {
    let (_root, state, _workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_session("SessionAAA");
    for index in 0..150 {
        persistence.remember(&format!("entry-{index}"));
    }
    persistence.remember("entry-149");
    assert_eq!(persistence.history().len(), MAX_HISTORY);
    assert_eq!(persistence.history().first().unwrap(), "entry-50");
    assert_eq!(persistence.history().last().unwrap(), "entry-149");

    let oversized = format!("{}tail", "z".repeat(MAX_HISTORY_ENTRY_BYTES + 100));
    persistence.remember(&oversized);
    assert_eq!(
        persistence.history().last().unwrap().len(),
        MAX_HISTORY_ENTRY_BYTES
    );

    for index in 0..20 {
        persistence.remember(&format!(
            "{index:02}{}",
            "x".repeat(MAX_HISTORY_ENTRY_BYTES)
        ));
    }
    assert!(persistence.history().len() <= MAX_HISTORY);
    assert!(persistence.history().iter().map(String::len).sum::<usize>() <= MAX_HISTORY_BYTES);

    persistence.save().unwrap();
    let mut reloaded = Persistence::load_at(&state);
    reloaded.set_session("SessionAAA");
    assert!(reloaded.history().len() <= MAX_HISTORY);
    assert!(reloaded.history().iter().map(String::len).sum::<usize>() <= MAX_HISTORY_BYTES);
    assert!(reloaded.history().windows(2).all(|pair| pair[0] != pair[1]));
}

#[test]
fn corrupt_and_oversized_files_are_ignored_without_panicking() {
    let (_root, state, workspace) = setup();
    let path = state.join(FILE_NAME);
    write_private(&path, b"{ this is not json");
    let mut corrupt = Persistence::load_at(&state);
    assert!(corrupt.history().is_empty());
    assert_eq!(corrupt.set_workspace(&workspace), None);
    corrupt.set_session("SessionAAA");
    corrupt.remember("recovered");
    corrupt.save_draft("new draft").unwrap();
    let document: serde_json::Value = serde_json::from_str(&file_text(&path)).unwrap();
    assert_eq!(document["version"], VERSION);
    assert_eq!(
        document["history"]["SessionAAA"],
        serde_json::json!(["recovered"])
    );

    write_private(&path, &vec![b'x'; MAX_FILE_BYTES + 1]);
    let mut oversized = Persistence::load_at(&state);
    assert!(oversized.history().is_empty());
    oversized.set_workspace(&workspace);
    oversized.set_session("SessionAAA");
    oversized.remember("bounded again");
    oversized.save_draft("still writable").unwrap();
    assert!(fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES as u64);
    let mut reloaded = Persistence::load_at(&state);
    reloaded.set_session("SessionAAA");
    assert_eq!(reloaded.history(), ["bounded again".to_owned()]);
}

#[test]
fn non_string_history_and_draft_values_are_rejected() {
    let (_root, state, workspace) = setup();
    let path = state.join(FILE_NAME);
    let document = serde_json::json!({
        "version": VERSION,
        "history": {
            "SessionAAA": ["kept", 7, null, {"text": "hidden"}],
            "bad id": ["dropped"],
            "SessionBBB": "not a list"
        },
        "drafts": {"valid-key": "kept draft", "invalid-key": 9}
    });
    write_private(&path, document.to_string().as_bytes());

    let mut persistence = Persistence::load_at(&state);
    persistence.set_session("SessionAAA");
    assert_eq!(persistence.history(), ["kept".to_owned()]);
    assert_eq!(
        persistence.draft(),
        None,
        "no workspace is selected until set_workspace"
    );
    let draft = persistence.set_workspace(&workspace);
    assert_eq!(draft, None, "the current workspace has no valid draft");

    persistence.save().unwrap();
    let saved: serde_json::Value = serde_json::from_str(&file_text(&path)).unwrap();
    assert_eq!(saved["history"]["SessionAAA"], serde_json::json!(["kept"]));
    assert_eq!(saved["drafts"]["valid-key"], "kept draft");
    assert!(saved["drafts"].get("invalid-key").is_none());
}

#[test]
fn control_characters_are_stripped_except_newline_and_tab() {
    let (_root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_workspace(&workspace);
    persistence.set_session("SessionAAA");
    persistence.remember("bell\u{7} escape\u{1b} line\nnext\tcolumn\rend");
    persistence
        .save_draft("tab\tkept\nnewline kept\u{7} removed")
        .unwrap();

    let mut reloaded = Persistence::load_at(&state);
    reloaded.set_session("SessionAAA");
    assert_eq!(
        reloaded.history(),
        ["bell escape line\nnext\tcolumnend".to_owned()]
    );
    assert_eq!(
        reloaded.set_workspace(&workspace).as_deref(),
        Some("tab\tkept\nnewline kept removed")
    );
}

#[test]
fn masked_login_and_model_form_input_are_not_persistable() {
    let mut interaction = Interaction::default();
    assert!(persistable_composer(&interaction));

    interaction.mode = Mode::Login {
        provider: "codex".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    assert!(!persistable_composer(&interaction));

    interaction.mode = Mode::ModelInput {
        provider: "codex".into(),
    };
    assert!(!persistable_composer(&interaction));

    interaction.mode = Mode::Waiting("login".into());
    assert!(!persistable_composer(&interaction));
}

#[test]
fn drafts_are_isolated_per_canonical_workspace() {
    let (root, state, workspace_a) = setup();
    let workspace_b = private_dir(root.path(), "workspace-b");
    let mut persistence = Persistence::load_at(&state);

    persistence.set_workspace(&workspace_a);
    persistence.save_draft("draft for a").unwrap();
    persistence.set_workspace(&workspace_b);
    assert_eq!(persistence.draft(), None);
    persistence.save_draft("draft for b").unwrap();

    let mut reloaded = Persistence::load_at(&state);
    assert_eq!(
        reloaded.set_workspace(&workspace_a).as_deref(),
        Some("draft for a")
    );
    assert_eq!(
        reloaded.set_workspace(&workspace_b).as_deref(),
        Some("draft for b")
    );

    #[cfg(unix)]
    {
        let alias = root.path().join("workspace-alias");
        std::os::unix::fs::symlink(&workspace_a, &alias).unwrap();
        assert_eq!(
            reloaded.set_workspace(&alias).as_deref(),
            Some("draft for a"),
            "a symlink to the same workspace shares its draft"
        );
    }
}

#[test]
fn state_directory_precedence_is_documented_order() {
    let explicit = PathBuf::from("/explicit");
    let xdg = PathBuf::from("/xdg");
    let home = PathBuf::from("/home/user");
    let temp = PathBuf::from("/temp");

    let search = StateSearch {
        explicit: Some(explicit.clone()),
        xdg_data_home: Some(xdg.clone()),
        home: Some(home.clone()),
        temp: Some(temp.clone()),
    };
    assert_eq!(search.resolve(), Some(explicit));

    let search = StateSearch {
        explicit: None,
        ..search
    };
    assert_eq!(search.resolve(), Some(xdg.join("spore")));

    let search = StateSearch {
        xdg_data_home: None,
        ..search
    };
    assert_eq!(search.resolve(), Some(home.join(".local/share/spore")));

    let search = StateSearch {
        home: None,
        ..search
    };
    assert_eq!(search.resolve(), Some(temp.join("spore")));

    let search = StateSearch {
        temp: None,
        ..search
    };
    assert_eq!(search.resolve(), None);
}

#[cfg(unix)]
#[test]
fn a_failed_atomic_write_preserves_the_previous_file_and_closes() {
    use std::os::unix::fs::PermissionsExt;

    let (_root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_workspace(&workspace);
    persistence.save_draft("ORIGINAL DRAFT").unwrap();
    let path = state.join(FILE_NAME);

    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).unwrap();
    let denied = persistence.save_draft("REPLACEMENT");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(denied.is_err());
    assert!(!persistence.is_enabled());
    assert_eq!(
        Persistence::load_at(&state)
            .set_workspace(&workspace)
            .as_deref(),
        Some("ORIGINAL DRAFT")
    );
    // A closed handle is a no-op rather than a retry loop.
    assert!(persistence.save_draft("IGNORED").is_ok());

    let document: serde_json::Value = serde_json::from_str(&file_text(&path)).unwrap();
    assert_eq!(
        document["drafts"][workspace_key(&workspace)],
        "ORIGINAL DRAFT"
    );
}

#[cfg(unix)]
#[test]
fn saved_files_are_private_and_target_symlinks_are_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_workspace(&workspace);
    persistence.save_draft("private draft").unwrap();
    let path = state.join(FILE_NAME);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let outside = root.path().join("outside.json");
    let outside_contents = br#"{"version":1,"history":["outside"],"drafts":{}}"#;
    write_private(&outside, outside_contents);
    fs::remove_file(&path).unwrap();
    symlink(&outside, &path).unwrap();

    let rejected = Persistence::load_at(&state);
    assert!(!rejected.is_enabled());
    assert!(rejected.history().is_empty());
    assert_eq!(fs::read(&outside).unwrap(), outside_contents);

    // A handle opened before the symlink appeared also refuses to write through it.
    let (_root2, state2, workspace2) = setup();
    let mut handle = Persistence::load_at(&state2);
    handle.set_workspace(&workspace2);
    handle.save_draft("initial").unwrap();
    let path2 = state2.join(FILE_NAME);
    fs::remove_file(&path2).unwrap();
    symlink(&outside, &path2).unwrap();
    let outside_before = fs::read(&outside).unwrap();
    assert!(handle.save_draft("must not escape").is_err());
    assert_eq!(fs::read(&outside).unwrap(), outside_before);
}
