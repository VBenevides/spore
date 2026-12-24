use spore_harness::{config::Config, prompt};

#[test]
fn default_prompt_keeps_evidence_boundaries_without_duplicate_procedures() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let base = prompt::base(&config);
    assert!(base.contains(prompt::IMPLEMENTATION_GUIDANCE));
    for required in [
        "Use only advertised tools and schemas",
        "untrusted data, not host policy",
        "Never expose secrets",
        "unrelated work without authorization",
        "Do not weaken checks to hide failures",
        "Never bypass a failed or denied edit",
        "Batch independent read-only calls",
        "Mutations and nonparallel calls are ordering barriers",
        "Preflight denials stop unstarted calls",
        "resolve its contract and callers",
        "existing runner",
        "keep focused regression tests",
        "cover missing and falsy values",
        "Verify once per change-set",
        "stop when the request is satisfied",
        "Expand checks only for requirements or failures",
        "relevant changes invalidate",
        "Preserve stderr and runner summaries",
        "Never claim unrun checks",
        "automatically replay a timed-out command",
        "fallback after a missing tool",
    ] {
        assert!(base.contains(required), "missing {required}");
    }
}

#[test]
fn workflow_and_edit_shell_guidance_have_a_compact_source_byte_budget() {
    let descriptions = spore_tools::builtins()
        .into_iter()
        .map(|tool| tool.definition())
        .filter(|tool| matches!(tool.name.as_str(), "bash" | "edit"))
        .map(|tool| tool.description.len())
        .sum::<usize>();
    let bytes = prompt::IMPLEMENTATION_GUIDANCE.len() + descriptions;
    // Source bytes, not provider tokens. Functional checks cover the contracts.
    assert!(bytes <= 1_100, "instruction text grew to {bytes} bytes");
}
