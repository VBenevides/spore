use serde_json::json;
use spore_harness::{checks::Check, config::Config, diagnostics::Server, prompt, state};
use spore_policy::{
    Mode, PermissionMode,
    guard::{Guard, GuardAction, GuardDecision},
};
use std::{collections::BTreeMap, path::Path};

fn check_read(guard: &Guard, path: &Path) -> GuardDecision {
    guard.check_file_tool(
        "read",
        &json!({ "path": path.to_string_lossy().into_owned() }),
    )
}

#[test]
fn force_read_only_host_sets_a_restricted_posture() {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: root.path().join("workspace"),
        state_dir: root.path().join("state"),
        delegation_enabled: true,
        max_subagents: 4,
        mode: Mode::Act,
        permission_mode: Some(PermissionMode::Permissive),
        tool_approvals: true,
        tools: vec!["read".into(), "write".into(), "bash".into()],
        web_network: true,
        sandbox_network: true,
        auto_resume: true,
        defer_optional_tools: true,
        modules: vec!["example".into()],
        post_edit_diagnostics: BTreeMap::from([(
            "rust".into(),
            Server {
                configuration: "rust-analyzer".into(),
                server: "rls".into(),
                language: "rust".into(),
            },
        )]),
        background_checks: BTreeMap::from([(
            "test".into(),
            Check {
                configuration: "cargo".into(),
                command: "cargo test".into(),
                inputs: vec!["Cargo.toml".into()],
                timeout_ms: 1_000,
            },
        )]),
        model: Some("test-model".into()),
        endpoint: Some("https://example.invalid/v1".into()),
        ..Default::default()
    };
    config.permissions.bash_allow = vec!["custom-allow*".into()];
    config.permissions.bash_deny = vec!["custom-deny*".into()];

    config.force_read_only_host("audit");

    assert!(config.read_only_host());
    assert_eq!(config.read_only_reason(), Some("audit"));
    assert_eq!(config.backend, "none");
    assert_eq!(config.container_image, None);
    assert!(!config.delegation_enabled);
    assert_eq!(config.max_subagents, 1);
    assert_eq!(config.mode, Mode::Ask);
    assert_eq!(config.permission_mode, Some(PermissionMode::Strict));
    assert!(!config.tool_approvals);
    assert_eq!(config.tools, vec!["read", "inspect"]);
    assert!(config.modules.is_empty());
    assert!(config.post_edit_diagnostics.is_empty());
    assert!(config.background_checks.is_empty());
    assert!(!config.web_network);
    assert!(!config.sandbox_network);
    assert!(!config.auto_resume);
    assert!(!config.defer_optional_tools);
    assert_eq!(config.model.as_deref(), Some("test-model"));
    assert_eq!(
        config.endpoint.as_deref(),
        Some("https://example.invalid/v1")
    );

    assert_eq!(config.permissions.outside_read, GuardAction::Allow);
    assert_eq!(config.permissions.outside_write, GuardAction::Deny);
    assert_eq!(config.permissions.outside_shell, GuardAction::Deny);
    assert_eq!(config.permissions.bash_default, GuardAction::Deny);
    assert!(config.permissions.bash_allow.is_empty());
    assert_eq!(config.permissions.bash_deny, vec!["custom-deny*"]);
    assert_eq!(config.permissions.protected_read, GuardAction::Deny);
    assert_eq!(config.permissions.protected_write, GuardAction::Deny);

    let protected = &config.permissions.protected_paths;
    for pattern in [
        ".ssh/**",
        ".aws/**",
        ".azure/**",
        ".kube/**",
        ".gnupg/**",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        ".bash_history",
        ".zsh_history",
        ".python_history",
        ".docker/config.json",
        ".config/gh/**",
        ".config/gcloud/**",
        ".mozilla/**",
        ".config/google-chrome/**",
        ".config/chromium/**",
        ".config/BraveSoftware/**",
        ".local/share/keyrings/**",
        ".env",
        ".env.*",
        "**/.env",
        "**/.env.*",
        "**/credentials.toml",
    ] {
        assert!(
            protected.iter().any(|candidate| candidate == pattern),
            "missing protected pattern {pattern}"
        );
    }
    let unique = protected.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), protected.len(), "patterns must be unique");
}

#[test]
fn validate_accepts_inspect_and_still_rejects_unknown_tools() {
    let mut config = Config {
        backend: "none".into(),
        delegation_enabled: false,
        tools: vec!["read".into(), "inspect".into()],
        ..Default::default()
    };
    config.validate().unwrap();

    config.tools.push("definitely_not_a_tool".into());
    assert_eq!(
        config.validate().unwrap_err(),
        "unknown or duplicate built-in tool"
    );
}

#[test]
fn forced_mode_allows_state_inside_workspace_with_private_permissions() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let mut normal = Config {
        workspace: workspace.clone(),
        state_dir: workspace.clone(),
        ..Default::default()
    };
    assert_eq!(
        normal.prepare_state().unwrap_err().to_string(),
        "state and credentials cannot be inside mounted project roots"
    );

    let mut forced = Config {
        workspace: workspace.clone(),
        state_dir: workspace.clone(),
        ..Default::default()
    };
    forced.force_read_only_host("test");
    forced.prepare_state().unwrap();
    assert_eq!(forced.state_dir, forced.workspace);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&forced.state_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
}

#[test]
fn forced_guard_policy_protects_state_and_credentials() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = Config {
        workspace: workspace.clone(),
        state_dir: workspace.join(".spore"),
        ..Default::default()
    };
    config.force_read_only_host("test");
    config.prepare_state().unwrap();

    let policy = config.guard_policy();
    assert_eq!(policy.outside_read, GuardAction::Allow);
    assert_eq!(policy.outside_write, GuardAction::Deny);
    assert_eq!(policy.outside_shell, GuardAction::Deny);
    assert_eq!(policy.bash_default, GuardAction::Deny);
    assert!(policy.bash_allow.is_empty());
    assert_eq!(policy.protected_read, GuardAction::Deny);
    assert_eq!(policy.protected_write, GuardAction::Deny);

    let absolute = config.state_dir.to_string_lossy().into_owned();
    let relative = config
        .state_dir
        .strip_prefix(&config.workspace)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(relative, ".spore");
    for pattern in [
        absolute.clone(),
        format!("{absolute}/**"),
        relative.clone(),
        format!("{relative}/**"),
        ".ssh/**".into(),
        ".aws/**".into(),
        ".bash_history".into(),
        "**/.env".into(),
        "**/credentials.toml".into(),
    ] {
        assert!(
            policy.protected_paths.contains(&pattern),
            "missing protected pattern {pattern}"
        );
    }
    let unique = policy
        .protected_paths
        .iter()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), policy.protected_paths.len());
}

#[test]
fn guard_blocks_state_secrets_and_credentials_but_allows_project_sources() {
    // Ouro can place TMPDIR under the host's protected .spore tree. This
    // fixture needs an ordinary project outside that tree, not weaker rules.
    #[cfg(unix)]
    let root = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(not(unix))]
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = Config {
        workspace: workspace.clone(),
        state_dir: workspace.join(".spore"),
        ..Default::default()
    };
    config.force_read_only_host("test");
    config.prepare_state().unwrap();

    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(workspace.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(workspace.join(".ssh")).unwrap();
    std::fs::write(workspace.join(".ssh/id_rsa"), "secret\n").unwrap();
    std::fs::write(workspace.join(".env"), "TOKEN=secret\n").unwrap();
    std::fs::write(workspace.join(".bash_history"), "secret\n").unwrap();
    std::fs::write(config.state_dir.join("auth/auth.json"), "{}\n").unwrap();

    let guard = Guard::new(config.guard_policy()).unwrap();
    guard.set_approval_policy(spore_policy::approval_policy::Mode::Strict);
    // The hard denial list (PERM-01) refuses these paths with no prompt.
    for denied in [
        config.state_dir.join("auth/auth.json"),
        workspace.join(".ssh/id_rsa"),
        workspace.join(".env"),
    ] {
        let decision = check_read(&guard, &denied);
        assert!(
            matches!(decision, GuardDecision::Deny(_)),
            "expected deny for {}: {decision:?}",
            denied.display()
        );
    }
    // A protected path outside the hard list still asks.
    let history = workspace.join(".bash_history");
    let decision = check_read(&guard, &history);
    assert!(
        matches!(decision, GuardDecision::Ask(_)),
        "expected ask for {}: {decision:?}",
        history.display()
    );
    assert_eq!(
        check_read(&guard, &workspace.join("src/main.rs")),
        GuardDecision::Allow
    );
}

#[test]
fn system_prompt_adds_host_inspection_text_only_when_forced() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = root.path().join("state");
    state::ensure_private_dir(&state_dir).unwrap();
    let mut config = Config {
        workspace,
        state_dir,
        backend: "none".into(),
        ..Default::default()
    };

    let normal = prompt::system(&config).unwrap();
    assert!(!normal.contains("HOST INSPECTION MODE"));

    config.force_read_only_host("policy test");
    let forced = prompt::system(&config).unwrap();
    assert!(forced.contains("HOST INSPECTION MODE"));
    assert!(forced.contains("Reason this session is read-only: policy test."));
}
