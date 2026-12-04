use spore_harness::{config::Config, resources::expand_mentions_with_history};
use spore_models::Message;

#[test]
fn exact_active_definition_is_reused_but_missing_or_partial_definitions_are_reloaded() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let text = "/skill:format-commit";
    let (first, _) = expand_mentions_with_history(&config, text, &[]);
    assert!(first.contains("<skill name=\"format-commit\""));
    let (second, loaded) = expand_mentions_with_history(&config, text, &[Message::user(&first)]);
    assert_eq!(loaded.len(), 1);
    assert!(second.contains("Use /skill:format-commit"));
    assert!(!second.contains("<skill "));
    assert!(!second.contains("git commit -F -"));

    for history in [
        vec![Message::assistant_text(&first)],
        vec![Message::user("Summary: format-commit was loaded")],
        vec![Message::user(
            first.replace("git commit -F -", "incomplete"),
        )],
        vec![Message::user(&second)],
        Vec::new(),
    ] {
        let (restored, _) = expand_mentions_with_history(&config, text, &history);
        assert_eq!(restored, first);
    }
}

#[test]
fn changed_definition_is_injected_and_revoked_access_is_not_reused() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("skills/local/SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let source = "---\nname: local\ndescription: Local skill\n---\nVERSION ONE";
    std::fs::write(&path, source).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let (first, _) = expand_mentions_with_history(&config, "/skill:local", &[]);
    let history = vec![Message::user(&first)];
    std::fs::write(&path, source.replace("VERSION ONE", "VERSION TWO")).unwrap();
    let (changed, _) = expand_mentions_with_history(&config, "/skill:local", &history);
    assert!(changed.contains("VERSION TWO"));
    assert!(changed.contains("<skill "));
    config.skills.insert(
        "local".into(),
        spore_harness::resources::SkillPreference {
            enabled: false,
            ..Default::default()
        },
    );
    let (denied, loaded) = expand_mentions_with_history(&config, "/skill:local", &history);
    assert!(loaded.is_empty());
    assert_eq!(denied, "/skill:local");
}
