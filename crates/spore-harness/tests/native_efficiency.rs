use spore_harness::{config::Config, prompt};

#[test]
fn compact_native_prompt_keeps_policy_context_and_verification_contracts() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let system = prompt::system(&config).unwrap();
    assert!(
        system.len() <= 2_300,
        "native prompt: {} bytes",
        system.len()
    );
    for required in [
        "You are Spore",
        "authorization",
        "untrusted",
        "secrets",
        "unrelated work without authorization",
        "denied edit",
        "ordering barriers",
        "Preflight denials",
        "existing runner",
        "relevant changes",
        "runner summaries",
        "jobs start",
        "service start",
        "session",
    ] {
        assert!(system.contains(required), "missing {required}");
    }
    assert!(config.tools.iter().any(|tool| tool == "search"));
    assert!(config.tools.iter().any(|tool| tool == "jobs"));
    assert!(config.tools.iter().any(|tool| tool == "service"));
}

#[test]
fn empty_workspace_snapshot_states_that_no_listing_is_needed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let snapshot = prompt::project_snapshot(&workspace);
    assert!(snapshot.contains("No files at session start"), "{snapshot}");
    assert!(snapshot.starts_with("<project>"));
    assert!(snapshot.ends_with("</project>"));
    assert!(!snapshot.contains(&workspace.display().to_string()));
}
