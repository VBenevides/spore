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

    for name in ["todo-solver", "spec-solver"] {
        let (prompt, loaded) = expand_mentions(&config, &format!("/skill:{name}"));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, name);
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
