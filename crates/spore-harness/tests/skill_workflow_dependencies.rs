use spore_harness::{
    config::Config,
    resources::{Resources, SkillPreference, expand_mentions},
};

fn config(root: &std::path::Path) -> Config {
    Config {
        workspace: root.into(),
        state_dir: root.join("state"),
        ..Default::default()
    }
}

#[test]
fn workflow_dependencies_receive_formatting_without_another_manual_invocation() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let resources = Resources::new(config.clone());
    assert!(!resources.skill_preference("format-commit").agent_visible);

    let (prompt, loaded) = expand_mentions(&config, "/skill:todo-solver");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "todo-solver");
    assert_eq!(loaded[0].invocation, "manual");
    assert!(
        loaded[0].references["dependencies/format-commit/SKILL.md"].contains("git commit -F -")
    );
    assert!(
        loaded[0]
            .references
            .contains_key("dependencies/format-commit/references/STE_WRITING.md")
    );
    assert!(prompt.contains("grants no additional commit authority"));
    assert!(!prompt.contains("<skill name=\"format-commit\""));
    assert!(!resources.skill_preference("format-commit").agent_visible);
}

#[test]
fn review_goal_activates_manual_audit_without_enabling_autonomous_loading() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.tools.clear();
    let template = spore_harness::goals::GoalTemplates::new(config.state_dir.clone())
        .get("full-analysis")
        .unwrap()
        .unwrap();
    let (prompt, loaded) = expand_mentions(&config, &template.objective);
    let audit = loaded
        .iter()
        .find(|skill| skill.name == "engineering-audit")
        .unwrap();
    assert_eq!(audit.invocation, "manual");
    assert!(!audit.model_invocable);
    assert!(prompt.contains("It does not prohibit this activated use"));
    assert_eq!(audit.references.len(), 33);
    for key in [
        "arch",
        "code",
        "time",
        "mem",
        "db",
        "data",
        "conc",
        "async",
        "cache",
        "net",
        "api",
        "dist",
        "rel",
        "scale",
        "res",
        "sec",
        "obs",
        "cfg",
        "test",
        "build",
        "ops",
        "cost",
        "ui",
        "pipe",
        "ai",
        "backend",
        "frontend",
        "sources",
        "operation-inventory",
        "report-template",
        "report-storage",
        "review-workflow",
        "STE_WRITING",
    ] {
        let path = format!("references/{key}.md");
        let content = audit.references.get(&path).unwrap();
        assert!(!content.is_empty(), "{path}");
        assert!(
            prompt.contains(&serde_json::to_string(content).unwrap()),
            "{path}"
        );
    }
}

#[test]
fn every_analysis_goal_activates_the_audit_and_the_planner() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let templates = spore_harness::goals::GoalTemplates::new(config.state_dir.clone());
    for name in ["security", "performance", "architecture", "full"] {
        let goal = templates.get(&format!("{name}-analysis")).unwrap().unwrap();
        let (_, loaded) = expand_mentions(&config, &goal.objective);
        for skill in ["engineering-audit", "todo-planner"] {
            assert!(
                loaded.iter().any(|found| found.name == skill),
                "{name} analysis did not activate {skill}"
            );
        }
    }
}

#[test]
fn document_goal_activates_both_required_manual_skills() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let template = spore_harness::goals::GoalTemplates::new(config.state_dir.clone())
        .get("document")
        .unwrap()
        .unwrap();
    let (_, loaded) = expand_mentions(&config, &template.objective);
    for name in ["update-changelog", "update-docs"] {
        assert!(
            loaded
                .iter()
                .any(|skill| skill.name == name && skill.invocation == "manual"),
            "document goal did not activate {name}"
        );
    }
}

#[test]
fn dependency_is_not_injected_for_other_prompts_or_disabled_skills() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    let (_, loaded) = expand_mentions(&config, "/skill:bug-analysis");
    assert!(
        !loaded[0]
            .references
            .contains_key("dependencies/format-commit/SKILL.md")
    );
    assert!(
        expand_mentions(&config, "Please use todo-solver")
            .1
            .is_empty()
    );

    config.skills.insert(
        "format-commit".into(),
        SkillPreference {
            enabled: false,
            agent_visible: false,
            user_visible: true,
        },
    );
    let (_, loaded) = expand_mentions(&config, "/skill:todo-solver");
    assert_eq!(loaded.len(), 1);
    assert!(
        !loaded[0]
            .references
            .contains_key("dependencies/format-commit/SKILL.md")
    );
    assert!(!loaded[0].text.contains("The host included format-commit"));
}
