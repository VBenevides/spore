use spore_harness::{
    config::{Config, MAX_SHELL_ENVIRONMENT_ENTRIES, MAX_SHELL_HOME_LENGTH},
    state,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn environment(
    entries: impl IntoIterator<Item = (&'static str, &'static str)>,
) -> BTreeMap<String, String> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[test]
fn allowlisted_shell_environment_keys_are_accepted() {
    let config = Config {
        shell_environment: environment([
            ("GOPATH", "/tmp/go"),
            ("GOMODCACHE", "/tmp/go/pkg/mod"),
            ("GOCACHE", "/tmp/go/cache"),
            ("GOTMPDIR", "/tmp/go/tmp"),
            ("GOROOT", "/usr/local/go"),
            ("PATH", "/usr/bin:/bin"),
        ]),
        ..Default::default()
    };
    config.validate().unwrap();
}

#[test]
fn credential_and_arbitrary_environment_keys_are_rejected() {
    for key in ["OPENCODE_GO_API_KEY", "OPENAI_API_KEY", "ARBITRARY_KEY"] {
        let config = Config {
            shell_environment: BTreeMap::from([(key.to_string(), "value".to_string())]),
            ..Default::default()
        };
        let error = config.validate().unwrap_err();
        assert!(
            error.contains("invalid shell environment"),
            "{key}: {error}"
        );
    }
}

#[test]
fn empty_environment_keys_are_rejected() {
    let config = Config {
        shell_environment: BTreeMap::from([(String::new(), "value".to_string())]),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("must not be empty"), "{error}");
}

#[test]
fn environment_entries_are_limited() {
    let config = Config {
        shell_environment: (0..=MAX_SHELL_ENVIRONMENT_ENTRIES)
            .map(|index| (format!("KEY_{index}"), "value".to_string()))
            .collect(),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("at most 64 entries"), "{error}");
}

#[test]
fn environment_values_are_limited() {
    let config = Config {
        shell_environment: BTreeMap::from([(
            "PATH".to_string(),
            "x".repeat(MAX_SHELL_HOME_LENGTH + 1),
        )]),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("invalid shell environment"), "{error}");
}

#[test]
fn relative_shell_home_is_rejected() {
    let config = Config {
        shell_home: Some(PathBuf::from("relative/shell-home")),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("absolute"), "{error}");
}

#[test]
fn shell_home_with_nul_is_rejected() {
    let config = Config {
        shell_home: Some(PathBuf::from("/tmp/shell\0home")),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("NUL"), "{error}");
}

#[test]
fn existing_shell_home_file_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("shell-home");
    std::fs::write(&path, b"not a directory").unwrap();
    let config = Config {
        shell_home: Some(path),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("directory"), "{error}");
}

#[cfg(unix)]
#[test]
fn symlinked_shell_home_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let link = root.path().join("shell-home");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let config = Config {
        shell_home: Some(link),
        ..Default::default()
    };
    let error = config.validate().unwrap_err();
    assert!(error.contains("symlink"), "{error}");
}

#[test]
fn existing_shell_home_directory_is_accepted() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("shell-home");
    std::fs::create_dir(&path).unwrap();
    let config = Config {
        shell_home: Some(path),
        ..Default::default()
    };
    config.validate().unwrap();
}

#[cfg(unix)]
#[test]
fn prepare_state_defaults_shell_home_to_a_private_state_directory() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let mut config = Config {
        workspace,
        state_dir: state_dir.clone(),
        shell_home: None,
        ..Default::default()
    };
    config.prepare_state().unwrap();
    let expected = state::shell_dir(&config.state_dir);
    assert_eq!(config.shell_home.as_deref(), Some(expected.as_path()));
    assert!(expected.is_dir());
    assert_eq!(
        std::fs::metadata(&expected).unwrap().permissions().mode() & 0o077,
        0
    );
}

#[test]
fn prepare_state_preserves_inherited_home_by_default_for_none() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let mut config = Config {
        backend: "none".into(),
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    config.prepare_state().unwrap();
    assert!(config.shell_home.is_none());
    assert!(!state::shell_dir(&config.state_dir).exists());

    config.inherit_environment = false;
    config.prepare_state().unwrap();
    let expected = state::shell_dir(&config.state_dir);
    assert_eq!(config.shell_home.as_deref(), Some(expected.as_path()));
    assert!(expected.is_dir());
}

#[cfg(unix)]
#[test]
fn prepare_state_creates_a_missing_supplied_shell_home() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let shell_home = root.path().join("custom-shell-home");
    assert!(!shell_home.exists());
    let mut config = Config {
        workspace,
        state_dir,
        shell_home: Some(shell_home.clone()),
        ..Default::default()
    };
    config.prepare_state().unwrap();
    assert_eq!(config.shell_home.as_deref(), Some(shell_home.as_path()));
    assert!(shell_home.is_dir());
    assert_eq!(
        std::fs::metadata(&shell_home).unwrap().permissions().mode() & 0o077,
        0
    );
}

#[test]
fn prepare_state_preserves_an_existing_shell_home_and_its_contents() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let shell_home = root.path().join("custom-shell-home");
    std::fs::create_dir(&shell_home).unwrap();
    let sentinel = shell_home.join("keep.txt");
    std::fs::write(&sentinel, b"keep").unwrap();
    let mut config = Config {
        workspace,
        state_dir,
        shell_home: Some(shell_home.clone()),
        ..Default::default()
    };
    config.prepare_state().unwrap();
    config.prepare_state().unwrap();
    assert_eq!(config.shell_home.as_deref(), Some(shell_home.as_path()));
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
}
