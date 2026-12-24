use spore_harness::{
    config::Config,
    resources::{Resources, expand_mentions, expand_mentions_with_history},
};

fn config(root: &std::path::Path) -> Config {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    Config {
        workspace,
        state_dir: root.join("state"),
        ..Config::default()
    }
}

#[test]
fn bundled_pdf_skill_includes_its_local_theme_without_installation() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let resources = Resources::new(config.clone());
    let skill = resources
        .skills()
        .unwrap()
        .into_iter()
        .find(|skill| skill.name == "generate-pdf")
        .unwrap();
    assert!(skill.path.starts_with("builtin"));
    assert!(!skill.model_invocable);
    let invocation = resources.invoke_manual("generate-pdf").unwrap();
    assert!(
        invocation
            .text
            .starts_with("Host prerequisite status: extensions.typst=true.")
    );
    assert!(invocation.text.contains("active execution environment"));
    assert!(invocation.text.contains(".agent-work/generate-report/"));
    assert_eq!(
        invocation.references["references/default_template.typ"],
        include_str!("../../../skills/generate-pdf/references/default_template.typ")
    );
    assert!(!invocation.references["references/default_template.typ"].contains("@preview/"));
    assert!(
        invocation
            .text
            .contains("optional starting point, not a strict format")
    );
    assert!(
        invocation
            .text
            .contains("Use its defaults only where the user has not specified a preference")
    );
    assert!(
        invocation
            .text
            .contains("When the user requests changes to an existing report")
    );
    assert!(!config.workspace.join(".agent-work").exists());
}

#[test]
fn disabled_typst_remains_invocable_with_an_explicit_unavailable_notice() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.extensions.typst = false;
    let (prompt, loaded) = expand_mentions(&config, "/skill:generate-pdf Create a report");
    assert_eq!(loaded.len(), 1);
    assert!(prompt.contains("Host prerequisite status: extensions.typst=false."));
    assert!(
        prompt.contains("PDF generation is unavailable because the Typst extension is disabled")
    );
    assert!(prompt.contains(
        "Do not create report files, run a compiler, install tools, or use another PDF generator"
    ));
    assert!(prompt.contains("Settings → Extensions"));
    assert!(!config.workspace.join(".agent-work").exists());
}

#[test]
fn enablement_changes_refresh_the_envelope_instead_of_reusing_stale_prerequisites() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    let (enabled_prompt, enabled) = expand_mentions(&config, "/skill:generate-pdf");
    config.extensions.typst = false;
    let history = [spore_models::Message::user(enabled_prompt)];
    let (disabled_prompt, disabled) =
        expand_mentions_with_history(&config, "/skill:generate-pdf", &history);
    assert!(disabled_prompt.contains("<skill name=\"generate-pdf\""));
    assert!(disabled_prompt.contains("extensions.typst=false"));
    assert_eq!(
        enabled[0].sha256, disabled[0].sha256,
        "runtime notes do not alter the source digest"
    );
}

#[test]
#[ignore = "requires the Typst CLI and local fonts; run explicitly to validate the bundled template"]
fn default_template_compiles_to_a_real_pdf() {
    let root = tempfile::tempdir().unwrap();
    let reports = root.path().join(".agent-work/generate-report");
    std::fs::create_dir_all(&reports).unwrap();
    let source = reports.join("report.typ");
    let pdf = reports.join("report.pdf");
    std::fs::write(
        &source,
        include_str!("../../../skills/generate-pdf/references/default_template.typ"),
    )
    .unwrap();
    let output = std::process::Command::new("typst")
        .arg("compile")
        .arg("--root")
        .arg(&reports)
        .arg(&source)
        .arg(&pdf)
        .current_dir(root.path())
        .env("TYPST_PACKAGE_CACHE_PATH", root.path().join("packages"))
        .output()
        .expect("Typst CLI must be installed for this explicit check");
    assert!(
        output.status.success(),
        "Typst failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert!(bytes.len() > 1000);
    assert!(source.is_file());
}
