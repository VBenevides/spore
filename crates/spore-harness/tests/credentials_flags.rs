//! Credential flags: each one exposes a narrow set of files and nothing else.
use spore_harness::config::Config;
use spore_policy::deny_paths::{Access, DenyPaths, Verdict};
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap()
}

/// A configuration whose state directory holds no saved lists, so the built-in
/// defaults decide and the test does not read the user's own file.
fn config(flag: &str) -> Config {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: workspace.path().into(),
        state_dir: state.path().to_path_buf(),
        ..Default::default()
    };
    match flag {
        "aws" => config.credentials_aws = true,
        "gcloud" => config.credentials_gcloud = true,
        "kubernetes" => config.credentials_kubernetes = true,
        _ => {}
    }
    // Keep the temporary directories alive for the whole test.
    std::mem::forget(state);
    std::mem::forget(workspace);
    config
}

fn readable(config: &Config, path: &Path) -> bool {
    let (paths, notice) = config.deny_paths();
    assert!(
        notice.is_none(),
        "the temporary state directory has no file"
    );
    let matcher = paths.matcher(&home()).unwrap();
    matcher.check(path, Access::Read) == Verdict::Allowed
}

fn denied(config: &Config, path: &Path) -> bool {
    let (paths, _) = config.deny_paths();
    let matcher = paths.matcher(&home()).unwrap();
    matches!(matcher.check(path, Access::Read), Verdict::Denied { .. })
}

#[test]
fn no_flag_leaves_every_credential_file_denied() {
    let config = config("none");
    for path in [
        home().join(".aws").join("credentials"),
        home().join(".config/gcloud/application_default_credentials.json"),
        home().join(".kube").join("config"),
    ] {
        assert!(denied(&config, &path), "{} stays denied", path.display());
    }
}

#[test]
fn the_aws_flag_exposes_the_key_files_only() {
    let config = config("aws");
    for path in [
        home().join(".aws").join("credentials"),
        home().join(".aws").join("config"),
    ] {
        assert!(
            readable(&config, &path),
            "{} becomes readable",
            path.display()
        );
    }
    // A cached session token is not a long-lived key and stays closed.
    let token = home().join(".aws/sso/cache").join("token.json");
    assert!(denied(&config, &token), "{} stays denied", token.display());
    // Other families are untouched.
    assert!(denied(&config, &home().join(".kube").join("config")));
}

#[test]
fn the_gcloud_flag_exposes_the_adc_files_only() {
    let config = config("gcloud");
    assert!(readable(
        &config,
        &home().join(".config/gcloud/application_default_credentials.json")
    ));
    assert!(readable(
        &config,
        &home().join(".config/gcloud").join("credentials.db")
    ));
    assert!(denied(
        &config,
        &home().join(".config/gcloud/legacy_credentials/x/db")
    ));
    assert!(denied(&config, &home().join(".aws").join("credentials")));
}

#[test]
fn the_kubernetes_flag_exposes_the_client_config_only() {
    let config = config("kubernetes");
    assert!(readable(&config, &home().join(".kube").join("config")));
    assert!(denied(&config, &home().join(".kube/cache/http/x")));
    assert!(denied(
        &config,
        &home().join(".config/gcloud/application_default_credentials.json")
    ));
}

#[test]
fn a_write_never_opens_through_an_exception() {
    let config = config("aws");
    let (paths, _) = config.deny_paths();
    let matcher = paths.matcher(&home()).unwrap();
    let key = home().join(".aws").join("credentials");
    assert_eq!(matcher.check(&key, Access::Write), Verdict::Allowed);
    // The deny_write list owns writes, so add one and confirm the exception
    // cannot open it.
    let mut paths = DenyPaths::default();
    paths.deny_write.push("~/.aws/credentials".into());
    paths.allow_exceptions.push("~/.aws/credentials".into());
    let matcher = paths.matcher(&home()).unwrap();
    assert!(matches!(
        matcher.check(&key, Access::Write),
        Verdict::Denied {
            list: "deny_write",
            ..
        }
    ));
}

#[test]
fn every_flag_is_editable_listed_and_restarts() {
    use spore_protocol::settings::{CONFIG_KEYS, RESETTABLE, RESTART_KEYS, group, kind, title};
    for (key, flag) in [
        ("credentials_aws", "aws"),
        ("credentials_gcloud", "gcloud"),
        ("credentials_kubernetes", "kubernetes"),
    ] {
        assert!(CONFIG_KEYS.contains(&key), "{key} is a setting");
        assert!(RESTART_KEYS.contains(&key), "{key} restarts the server");
        assert!(RESETTABLE.contains(&key), "{key} has a default");
        assert_eq!(kind(key), "boolean", "{key}");
        assert_eq!(group(key), "Sandbox", "{key}");
        assert!(title(key).contains("credentials"), "{key}");
        let config = config(flag);
        let (paths, _) = config.deny_paths();
        assert!(
            paths.allow_exceptions.len() > DenyPaths::default().allow_exceptions.len(),
            "{key} adds an exception row"
        );
    }
}
