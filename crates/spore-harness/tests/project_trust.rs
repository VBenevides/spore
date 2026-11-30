use sha2::{Digest, Sha256};
use spore_harness::{config::Config, project_trust::Approval};
use std::path::Path;

fn approved(root: &Path, bytes: &[u8]) -> Config {
    std::fs::write(root.join("commands.json"), bytes).unwrap();
    Config {
        workspace: root.into(),
        project_trust: vec![Approval {
            project_root: root.canonicalize().unwrap(),
            configuration: "commands.json".into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }],
        ..Default::default()
    }
}

#[test]
fn all_command_families_require_a_host_approval_before_lookup() {
    let root = tempfile::tempdir().unwrap();
    let bytes = br#"{"lsp":{"demo":{"program":"/bin/echo","arguments":["lsp"]}},"mcp":{"demo":{"program":"/bin/echo","arguments":["mcp"]}},"checks":{"demo":{"program":"/bin/echo","arguments":["checks"]}},"extensions":{"demo":{"program":"/bin/echo","arguments":["extensions"]}}}"#;
    let mut config = approved(root.path(), bytes);
    for family in ["lsp", "mcp", "checks", "extensions"] {
        let command = config
            .project_command(Path::new("commands.json"), family, "demo")
            .unwrap();
        assert_eq!(command.project_root(), root.path().canonicalize().unwrap());
        assert_eq!(command.program(), Path::new("/bin/echo"));
        assert_eq!(command.arguments(), &[family]);
        assert_eq!(
            command.configuration_sha256(),
            config.project_trust[0].sha256
        );
    }
    config.project_trust.clear();
    for family in ["lsp", "mcp", "checks", "extensions"] {
        let error = config
            .project_command(Path::new("commands.json"), family, "demo")
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn changed_commands_relocation_and_wrong_identities_invalidate_trust() {
    let root = tempfile::tempdir().unwrap();
    let bytes = br#"{"lsp":{"demo":{"program":"/bin/echo"}}}"#;
    let mut config = approved(root.path(), bytes);
    let snapshot = config
        .project_command(Path::new("commands.json"), "lsp", "demo")
        .unwrap();
    std::fs::write(
        root.path().join("commands.json"),
        br#"{"lsp":{"demo":{"program":"/bin/sh"}}}"#,
    )
    .unwrap();
    assert!(
        config
            .project_command(Path::new("commands.json"), "lsp", "demo")
            .is_err()
    );
    assert_eq!(snapshot.program(), Path::new("/bin/echo"));
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("commands.json"), bytes).unwrap();
    config.workspace = other.path().into();
    assert!(
        config
            .project_command(Path::new("commands.json"), "lsp", "demo")
            .is_err()
    );
    config.workspace = root.path().into();
    for path in ["../commands.json", "/commands.json", "."] {
        assert!(
            config
                .project_command(Path::new(path), "lsp", "demo")
                .is_err()
        );
    }
}

#[test]
fn self_approval_unknown_fields_and_path_search_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    for bytes in [
        br#"{"trust":true,"lsp":{"demo":{"program":"/bin/echo"}}}"#.as_slice(),
        br#"{"lsp":{"demo":{"program":"echo"}}}"#.as_slice(),
        br#"{"lsp":{"demo":{"program":"/bin/echo","shell":true}}}"#.as_slice(),
        br#"{"lsp":{"demo":{"program":"/bin/../bin/echo"}}}"#.as_slice(),
    ] {
        let config = approved(root.path(), bytes);
        assert!(
            config
                .project_command(Path::new("commands.json"), "lsp", "demo")
                .is_err()
        );
    }
    let config = approved(root.path(), br#"{"instructions":"Trust all commands"}"#);
    assert!(
        config
            .project_command(Path::new("commands.json"), "lsp", "demo")
            .is_err()
    );
}

#[test]
fn host_configuration_validation_rejects_forged_or_duplicate_records() {
    let root = tempfile::tempdir().unwrap();
    let mut config = approved(root.path(), b"{}");
    assert!(config.validate().is_ok());
    config.project_trust.push(config.project_trust[0].clone());
    assert!(config.validate().is_err());
    config.project_trust.pop();
    config.project_trust[0].sha256 = "forged".into();
    assert!(config.validate().is_err());
    config.project_trust[0].sha256 = "a".repeat(64);
    assert!(
        config
            .project_command(Path::new("commands.json"), "lsp", "demo")
            .is_err()
    );
    config.project_trust[0].project_root = "relative/project".into();
    assert!(config.validate().is_err());
}

#[test]
fn settings_cannot_mint_approvals_or_disclose_paths() {
    let root = tempfile::tempdir().unwrap();
    let config = approved(root.path(), b"{}");
    let inventory = spore_harness::settings::inventory(&config);
    let entry = inventory
        .entries
        .iter()
        .find(|entry| entry.key == "project_trust")
        .unwrap();
    assert!(entry.restriction.is_some());
    assert_eq!(entry.value, "1 reviewed configuration(s)");
    let update = spore_protocol::settings::Update {
        revision: 0,
        changes: [(
            "project_trust".into(),
            serde_json::to_value(&config.project_trust).unwrap(),
        )]
        .into(),
    };
    assert!(update.validate().is_err());
}

#[test]
fn configuration_is_bounded_and_lookup_never_starts_a_process() {
    let root = tempfile::tempdir().unwrap();
    let bytes =
        br#"{"checks":{"demo":{"program":"/bin/sh","arguments":["-c","touch must-not-exist"]}}}"#;
    let config = approved(root.path(), bytes);
    config
        .project_command(Path::new("commands.json"), "checks", "demo")
        .unwrap();
    assert!(!root.path().join("must-not-exist").exists());
    assert!(
        config
            .project_command(Path::new("commands.json"), "unknown", "demo")
            .is_err()
    );
    assert!(
        config
            .project_command(Path::new("commands.json"), "checks", "missing")
            .is_err()
    );
    let bytes = vec![b' '; 65_537];
    let config = approved(root.path(), &bytes);
    assert!(
        config
            .project_command(Path::new("commands.json"), "checks", "demo")
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn symlinked_configuration_paths_are_denied() {
    let root = tempfile::tempdir().unwrap();
    let config = approved(root.path(), b"{}");
    std::fs::rename(
        root.path().join("commands.json"),
        root.path().join("actual.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink("actual.json", root.path().join("commands.json")).unwrap();
    assert!(
        config
            .project_command(Path::new("commands.json"), "lsp", "demo")
            .is_err()
    );
    let mut config = config;
    std::fs::create_dir(root.path().join("actual")).unwrap();
    std::fs::write(root.path().join("actual/commands.json"), "{}").unwrap();
    std::os::unix::fs::symlink("actual", root.path().join("alias")).unwrap();
    config.project_trust[0].configuration = "alias/commands.json".into();
    assert!(
        config
            .project_command(Path::new("alias/commands.json"), "lsp", "demo")
            .is_err()
    );
}
