use spore_harness::{config::Config, prompt};

#[test]
fn default_prompt_contains_evidence_checkpoints_without_weakening_safety() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let base = prompt::base(&config);
    for required in [
        "map each requirement and edge case",
        "test or inspection",
        "Do not reconstruct hidden tests",
        "Preserve existing identifiers",
        "explicit requirement or observed failure",
        "update its known call sites",
        "Keep regression tests for new behavior in the final patch",
        "Never cache shell results by command text alone",
        "Preserve stderr",
        "source, dependencies, configuration, generated inputs, or environment",
        "Separate inspection and formatting",
        "Never automatically replay a timed-out command",
        "check every requirement and edge case against observed evidence",
        "Do not weaken checks",
        "Never expose secrets",
    ] {
        assert!(base.contains(required), "missing {required}");
    }
}
