use serde_json::json;
use spore_agent::Tool;
use spore_harness::{
    config::Config,
    resources::{Resources, SkillPreference},
    settings_store::Store,
};
use spore_policy::fake::FakeEnvironment;
use tokio_util::sync::CancellationToken;

fn config(root: &std::path::Path) -> Config {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Config {
        workspace,
        state_dir: root.join("state"),
        ..Default::default()
    }
}

fn local_skill(config: &Config, name: &str, source: &str) {
    let path = config.state_dir.join("skills").join(name).join("SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, source).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            &config.state_dir,
            &config.state_dir.join("skills"),
            path.parent().unwrap(),
        ] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn system_skill_list_contains_only_visible_resolved_names() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    assert!(
        !spore_harness::prompt::system(&config)
            .unwrap()
            .contains("<available_skills>")
    );
    let description = "d".repeat(200);
    local_skill(
        &config,
        "visible",
        &format!("---\nname: visible\ndescription: {description}\n---\nPRIVATE_BODY"),
    );
    local_skill(
        &config,
        "hidden",
        "---\nname: hidden\ndescription: HIDDEN_DESCRIPTION\ndisable-model-invocation: true\n---\nHIDDEN_BODY",
    );
    // An identical workspace source resolves to the existing single skill name.
    let native = config.workspace.join("skills/visible");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::write(
        native.join("SKILL.md"),
        std::fs::read(config.state_dir.join("skills/visible/SKILL.md")).unwrap(),
    )
    .unwrap();
    let system = spore_harness::prompt::system(&config).unwrap();
    let section = system
        .split("<available_skills>")
        .nth(1)
        .unwrap()
        .split("</available_skills>")
        .next()
        .unwrap();
    assert_eq!(section, "\n- visible\n");
    assert!(!system.contains(&description));
    assert!(!system.contains("PRIVATE_BODY"));
    assert!(!section.contains("global-skills"));
    assert!(!section.contains(config.state_dir.to_str().unwrap()));
    assert_eq!(spore_harness::prompt::view(&config).unwrap().system, system);
    assert!(
        spore_harness::prompt::child_system(&config)
            .unwrap()
            .contains(section)
    );
}

#[tokio::test]
async fn skill_short_descriptions_are_bounded_without_rewriting_sources() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let description = "x".repeat(220);
    let source = format!("---\nname: short-meta\ndescription: {description}\n---\nUNCHANGED BODY");
    local_skill(&config, "short-meta", &source);
    let native = config.workspace.join("skills/native-meta");
    std::fs::create_dir_all(&native).unwrap();
    let native_source = source.replace("short-meta", "native-meta");
    std::fs::write(native.join("SKILL.md"), &native_source).unwrap();
    let resources = Resources::new(config.clone());
    for skill in resources.skill_inventory().unwrap() {
        assert!(!skill.description.is_empty());
        assert!(skill.description.chars().count() <= 200);
    }
    let listed = resources
        .execute(
            json!({"action":"list"}),
            &FakeEnvironment::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    for entry in listed["resources"].as_array().unwrap() {
        assert!(entry["description"].as_str().unwrap().chars().count() <= 200);
    }
    for name in ["short-meta", "native-meta"] {
        assert_eq!(
            resources.invoke_manual(name).unwrap().text,
            "UNCHANGED BODY"
        );
    }
    assert_eq!(
        std::fs::read_to_string(config.state_dir.join("skills/short-meta/SKILL.md")).unwrap(),
        source
    );
    assert_eq!(
        std::fs::read_to_string(native.join("SKILL.md")).unwrap(),
        native_source
    );
    let system = spore_harness::prompt::system(&config).unwrap();
    assert!(!system.contains(&description));
}

#[tokio::test]
async fn bundle_is_available_without_installation_but_hidden_from_the_agent() {
    let root = tempfile::tempdir().unwrap();
    let resources = Resources::new(config(root.path()));
    let skills = resources.skills().unwrap();
    assert_eq!(skills.len(), 10);
    assert!(
        skills
            .iter()
            .all(|skill| skill.path.starts_with("builtin") && !skill.model_invocable)
    );
    let invocation = resources.invoke_manual("todo-solver").unwrap();
    assert!(invocation.text.contains("TODO Solver"));
    assert!(invocation.untrusted_reference_text);
    let environment = FakeEnvironment::default();
    let listed = resources
        .execute(
            json!({"action":"list"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&listed).unwrap()["resources"],
        json!([])
    );
    assert!(
        resources
            .execute(
                json!({"action":"load", "name":"todo-solver"}),
                &environment,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn specification_skills_are_not_bundled_or_resolved() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let resources = Resources::new(config.clone());
    let skills = resources.skills().unwrap();
    for name in ["spec-planner", "spec-solver"] {
        assert!(!skills.iter().any(|skill| skill.name == name));
        assert!(resources.invoke_manual(name).is_err());
        let mention = format!("/skill:{name}");
        let (prompt, loaded) = spore_harness::resources::expand_mentions(&config, &mention);
        assert_eq!(prompt, mention);
        assert!(loaded.is_empty());
        assert!(
            resources
                .execute(
                    json!({"action":"reference", "name":format!("{name}/references/STE_WRITING.md")}),
                    &FakeEnvironment::default(),
                    CancellationToken::new(),
                )
                .await
                .is_err()
        );
    }
}

#[test]
fn a_local_copy_overrides_the_bundle_and_removal_restores_it() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(
        &config,
        "todo-solver",
        "---\nname: todo-solver\ndescription: Local solver\n---\nLOCAL BODY",
    );
    let resources = Resources::new(config.clone());
    assert_eq!(
        resources.invoke_manual("todo-solver").unwrap().text,
        "LOCAL BODY"
    );
    let skill = resources
        .skill_inventory()
        .unwrap()
        .into_iter()
        .find(|skill| skill.name == "todo-solver")
        .unwrap();
    assert!(skill.path.is_absolute());
    std::fs::remove_file(config.state_dir.join("skills/todo-solver/SKILL.md")).unwrap();
    assert!(
        resources
            .invoke_manual("todo-solver")
            .unwrap()
            .text
            .contains("TODO Solver")
    );
}

#[test]
fn a_bad_local_copy_blocks_fallback_without_hiding_other_skills() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(&config, "todo-solver", "invalid skill");
    let resources = Resources::new(config);
    assert!(resources.invoke_manual("todo-solver").is_err());
    assert!(resources.invoke_manual("format-commit").is_ok());
    let inventory = resources.skill_inventory().unwrap();
    assert!(
        inventory
            .iter()
            .any(|skill| skill.name == "todo-solver"
                && skill.description.starts_with("Unavailable:"))
    );
    assert!(
        !resources
            .skills()
            .unwrap()
            .iter()
            .any(|skill| skill.name == "todo-solver")
    );
}

#[tokio::test]
async fn preferences_control_both_invocation_paths_and_preserve_frontmatter() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    local_skill(
        &config,
        "restricted",
        "---\nname: restricted\ndescription: Restricted\ndisable-model-invocation: true\n---\nBODY",
    );
    config.skills.insert(
        "restricted".into(),
        SkillPreference {
            enabled: true,
            user_visible: true,
            agent_visible: true,
        },
    );
    config.skills.insert(
        "todo-solver".into(),
        SkillPreference {
            enabled: false,
            user_visible: true,
            agent_visible: true,
        },
    );
    config.skills.insert(
        "bug-analysis".into(),
        SkillPreference {
            enabled: true,
            user_visible: true,
            agent_visible: true,
        },
    );
    let resources = Resources::new(config);
    assert!(resources.invoke_manual("todo-solver").is_err());
    assert!(
        !resources
            .skills()
            .unwrap()
            .iter()
            .any(|skill| skill.name == "todo-solver")
    );
    assert!(resources.invoke_manual("restricted").is_ok());
    let environment = FakeEnvironment::default();
    for name in ["todo-solver", "restricted"] {
        assert!(
            resources
                .execute(
                    json!({"action":"load","name":name}),
                    &environment,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    let list = resources
        .execute(
            json!({"action":"list"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(list.contains("bug-analysis"));
    assert!(!list.contains("restricted"));
    // Loading reference text still grants no execution authority.
    let loaded = resources
        .execute(
            json!({"action":"load","name":"bug-analysis"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(loaded.contains("Do not propose a fix from an error message alone"));
    // Frontmatter still overrides an explicit agent-visible preference.
    assert!(
        resources
            .execute(
                json!({"action":"load","name":"format-commit"}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn agent_and_user_visibility_are_independent_and_frontmatter_still_wins() {
    let root = tempfile::tempdir().unwrap();
    let base = config(root.path());
    local_skill(
        &base,
        "independent",
        "---\nname: independent\ndescription: Independent visibility\n---\nBODY",
    );
    local_skill(
        &base,
        "blocked",
        "---\nname: blocked\ndescription: Frontmatter restriction\ndisable-model-invocation: true\n---\nBODY",
    );
    for (agent_visible, user_visible) in
        [(true, false), (false, true), (true, true), (false, false)]
    {
        let mut config = base.clone();
        for name in ["independent", "blocked"] {
            config.skills.insert(
                name.into(),
                SkillPreference {
                    enabled: true,
                    agent_visible,
                    user_visible,
                },
            );
        }
        let resources = Resources::new(config);
        assert_eq!(
            resources
                .skills()
                .unwrap()
                .iter()
                .any(|skill| skill.name == "independent"),
            user_visible
        );
        assert_eq!(resources.invoke_manual("independent").is_ok(), user_visible);
        assert_eq!(resources.invoke_manual("blocked").is_ok(), user_visible);
        let environment = FakeEnvironment::default();
        assert_eq!(
            resources
                .execute(
                    json!({"action":"load", "name":"independent"}),
                    &environment,
                    CancellationToken::new()
                )
                .await
                .is_ok(),
            agent_visible
        );
        assert!(
            resources
                .execute(
                    json!({"action":"load", "name":"blocked"}),
                    &environment,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    let legacy: SkillPreference =
        serde_saphyr::from_str("enabled: true\nagent_visible: false\n").unwrap();
    assert!(
        legacy.user_visible,
        "existing configurations keep manual invocation"
    );
}

#[test]
fn settings_expose_two_checkboxes_and_persist_preferences() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    spore_harness::state::ensure_layout(&config.state_dir).unwrap();
    config
        .save_yaml(&config.state_dir.join("config.yml"))
        .unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    let snapshot = store.snapshot(&config).unwrap();
    for field in ["enabled", "agent_visible", "user_visible"] {
        let key = format!("skills.todo-solver.{field}");
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert_eq!(entry.kind, "boolean");
        assert_eq!(entry.source, "Built-in");
        assert_eq!(entry.group, "AI Capabilities");
    }
    let update = spore_protocol::settings::Update {
        revision: snapshot.revision,
        changes: std::collections::BTreeMap::from([
            ("skills.todo-solver.enabled".into(), json!(false)),
            ("skills.todo-solver.agent_visible".into(), json!(true)),
            ("skills.todo-solver.user_visible".into(), json!(false)),
        ]),
    };
    update.validate().unwrap();
    assert_eq!(
        spore_protocol::settings::restart_keys(&update.changes).len(),
        3
    );
    store.apply(&update).unwrap();
    let saved = Config::load(&config.state_dir.join("config.yml")).unwrap();
    assert!(!saved.skills["todo-solver"].enabled);
    assert!(saved.skills["todo-solver"].agent_visible);
    assert!(!saved.skills["todo-solver"].user_visible);
    assert!(Resources::new(saved).invoke_manual("todo-solver").is_err());
}

#[test]
fn malformed_preference_keys_are_rejected() {
    for key in [
        "skills../enabled",
        "skills.foo.unknown",
        "skills..enabled",
        "skills.foo.bar.enabled",
    ] {
        let update = spore_protocol::settings::Update {
            revision: 0,
            changes: std::collections::BTreeMap::from([(key.into(), json!(true))]),
        };
        assert!(update.validate().is_err(), "{key}");
    }
}

#[tokio::test]
async fn bundled_references_work_offline_without_path_traversal_or_local_fallback() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let resources = Resources::new(config.clone());
    let environment = FakeEnvironment::default();
    let reference = resources
        .execute(
            json!({"action":"reference","name":"todo-solver/references/STE_WRITING.md"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&reference).unwrap();
    assert_eq!(
        value["text"],
        include_str!("../../../skills/todo-solver/references/STE_WRITING.md")
    );
    assert_eq!(value["untrusted_reference_text"], true);
    for path in [
        "../todo-solver/references/STE_WRITING.md",
        "todo-solver/../SKILL.md",
        "todo-solver/SKILL.md",
    ] {
        assert!(
            resources
                .execute(
                    json!({"action":"reference","name":path}),
                    &environment,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    local_skill(
        &config,
        "todo-solver",
        "---\nname: todo-solver\ndescription: Local\n---\nLOCAL",
    );
    assert!(
        resources
            .execute(
                json!({"action":"reference","name":"todo-solver/references/STE_WRITING.md"}),
                &environment,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}

fn local_reference(config: &Config, name: &str, relative: &str, text: &str) -> std::path::PathBuf {
    let path = config.state_dir.join("skills").join(name).join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

#[tokio::test]
async fn installed_bug_analysis_explains_its_source_and_loads_its_own_reference() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    local_skill(
        &config,
        "bug-analysis",
        include_str!("../../../skills/bug-analysis/SKILL.md"),
    );
    let path = local_reference(
        &config,
        "bug-analysis",
        "references/STE_WRITING.md",
        "LOCAL WRITING RULES",
    );
    let (prompt, loaded) =
        spore_harness::resources::expand_mentions(&config, "/skill:bug-analysis");
    assert_eq!(loaded.len(), 1);
    assert!(
        prompt.contains("global-skills is a source label, not a filesystem path"),
        "{prompt}"
    );
    assert!(
        prompt.contains("action=reference, name=bug-analysis/<relative path>"),
        "{prompt}"
    );
    assert!(!prompt.contains(config.state_dir.to_str().unwrap()));
    assert!(prompt.contains("LOCAL WRITING RULES"), "{prompt}");
    assert_eq!(
        loaded[0].references["references/STE_WRITING.md"],
        "LOCAL WRITING RULES"
    );
    let resources = Resources::new(config.clone());
    let environment = FakeEnvironment::default();
    let request = json!({"action":"reference", "name":"bug-analysis/references/STE_WRITING.md"});
    let output = resources
        .execute(request.clone(), &environment, CancellationToken::new())
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["text"], "LOCAL WRITING RULES");
    assert_eq!(value["untrusted_reference_text"], true);
    assert!(!output.contains(config.state_dir.to_str().unwrap()));
    std::fs::write(&path, "UPDATED LOCAL RULES").unwrap();
    let output = resources
        .execute(request, &environment, CancellationToken::new())
        .await
        .unwrap();
    let updated: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(updated["text"], "UPDATED LOCAL RULES");
    assert_ne!(updated["sha256"], value["sha256"]);
    config.skills.insert(
        "bug-analysis".into(),
        SkillPreference {
            enabled: true,
            agent_visible: true,
            user_visible: true,
        },
    );
    let output = Resources::new(config)
        .execute(
            json!({"action":"load", "name":"bug-analysis"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let loaded: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        loaded["references"]["references/STE_WRITING.md"],
        "UPDATED LOCAL RULES"
    );
    assert!(
        loaded["reference_help"]
            .as_str()
            .unwrap()
            .contains("not a filesystem path")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn installed_references_reject_traversal_symlinks_and_public_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(
        &config,
        "format-commit",
        include_str!("../../../skills/format-commit/SKILL.md"),
    );
    let reference = local_reference(
        &config,
        "format-commit",
        "references/STE_WRITING.md",
        "LOCAL RULES",
    );
    let environment = FakeEnvironment::default();
    let resources = Resources::new(config.clone());
    for path in [
        "../format-commit/references/STE_WRITING.md",
        "format-commit/../outside.md",
        "format-commit/references/../../other/secret.md",
        "format-commit//etc/passwd",
        "format-commit/SKILL.md",
        "format-commit/references/MISSING.md",
    ] {
        assert!(
            resources
                .execute(
                    json!({"action":"reference", "name":path}),
                    &environment,
                    CancellationToken::new()
                )
                .await
                .is_err(),
            "{path}"
        );
    }
    let request = json!({"action":"reference", "name":"format-commit/references/STE_WRITING.md"});
    std::fs::set_permissions(&reference, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        resources
            .execute(request.clone(), &environment, CancellationToken::new())
            .await
            .is_err()
    );
    std::fs::remove_file(&reference).unwrap();
    let outside = root.path().join("outside.md");
    std::fs::write(&outside, "PRIVATE OUTSIDE TEXT").unwrap();
    symlink(&outside, &reference).unwrap();
    assert!(
        resources
            .execute(request.clone(), &environment, CancellationToken::new())
            .await
            .is_err()
    );
    std::fs::remove_file(&reference).unwrap();
    std::fs::remove_dir(reference.parent().unwrap()).unwrap();
    symlink(root.path(), reference.parent().unwrap()).unwrap();
    assert!(
        resources
            .execute(request, &environment, CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn installed_references_keep_text_limits_and_inactive_skills_closed() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    local_skill(
        &config,
        "format-commit",
        include_str!("../../../skills/format-commit/SKILL.md"),
    );
    let reference = local_reference(
        &config,
        "format-commit",
        "references/STE_WRITING.md",
        "LOCAL RULES",
    );
    let resources = Resources::new(config.clone());
    let environment = FakeEnvironment::default();
    let request = json!({"action":"reference", "name":"format-commit/references/STE_WRITING.md"});
    for bytes in [vec![b'x'; 16_001], vec![0], vec![0xff]] {
        std::fs::write(&reference, bytes).unwrap();
        assert!(
            resources
                .execute(request.clone(), &environment, CancellationToken::new())
                .await
                .is_err()
        );
    }
    std::fs::write(&reference, "LOCAL RULES").unwrap();
    config.skills.insert(
        "format-commit".into(),
        SkillPreference {
            enabled: false,
            agent_visible: true,
            user_visible: true,
        },
    );
    assert!(
        Resources::new(config)
            .execute(request, &environment, CancellationToken::new())
            .await
            .is_err()
    );
}

#[test]
fn required_native_references_arrive_without_resource_tools() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.tools.clear();
    for name in [
        "bug-analysis",
        "clean-agent-work",
        "engineering-audit",
        "format-commit",
        "ste-writing",
        "todo-planner",
        "todo-solver",
        "update-changelog",
        "update-docs",
    ] {
        let (prompt, loaded) =
            spore_harness::resources::expand_mentions(&config, &format!("/skill:{name}"));
        assert_eq!(loaded.len(), 1, "{name}");
        let expected = match name {
            "engineering-audit" => 33,
            "todo-solver" => 5,
            "update-changelog" => 2,
            "update-docs" => 4,
            _ => 1,
        };
        assert_eq!(loaded[0].references.len(), expected, "{name}");
        let (path, text) = loaded[0]
            .references
            .iter()
            .find(|(path, _)| !path.starts_with("dependencies/"))
            .unwrap();
        assert!(prompt.contains(path), "{name}");
        let encoded = serde_json::to_string(text).unwrap();
        assert!(prompt.contains(&encoded), "{name}");
        assert!(
            prompt.contains("Read it here without tool discovery"),
            "{name}"
        );
        assert!(!text.is_empty());
        assert!(loaded[0].untrusted_reference_text);
    }
}

#[test]
fn workspace_native_references_use_the_selected_source() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let directory = config.workspace.join("skills/format-commit");
    std::fs::create_dir_all(directory.join("references")).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        include_str!("../../../skills/format-commit/SKILL.md"),
    )
    .unwrap();
    let reference = directory.join("references/STE_WRITING.md");
    std::fs::write(&reference, "WORKSPACE RULES").unwrap();
    let resources = Resources::new(config);
    assert_eq!(
        resources.invoke_manual("format-commit").unwrap().references["references/STE_WRITING.md"],
        "WORKSPACE RULES"
    );
    std::fs::remove_file(reference).unwrap();
    assert!(resources.invoke_manual("format-commit").is_err());
}

#[cfg(unix)]
#[test]
fn required_global_references_fail_closed_without_bundle_fallback() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(
        &config,
        "format-commit",
        include_str!("../../../skills/format-commit/SKILL.md"),
    );
    let resources = Resources::new(config.clone());
    assert!(resources.invoke_manual("format-commit").is_err());
    let reference = local_reference(
        &config,
        "format-commit",
        "references/STE_WRITING.md",
        "LOCAL RULES",
    );
    for bytes in [vec![b'x'; 16_001], vec![0], vec![0xff]] {
        std::fs::write(&reference, bytes).unwrap();
        assert!(resources.invoke_manual("format-commit").is_err());
    }
    std::fs::write(&reference, "LOCAL RULES").unwrap();
    std::fs::set_permissions(&reference, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(resources.invoke_manual("format-commit").is_err());
    std::fs::remove_file(&reference).unwrap();
    let outside = root.path().join("outside.md");
    std::fs::write(&outside, "OUTSIDE RULES").unwrap();
    symlink(outside, reference).unwrap();
    assert!(resources.invoke_manual("format-commit").is_err());
}

#[test]
fn a_global_bundled_copy_takes_priority_over_the_workspace_copy() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let workspace_copy = config.workspace.join("skills/todo-solver/SKILL.md");
    std::fs::create_dir_all(workspace_copy.parent().unwrap()).unwrap();
    std::fs::write(
        workspace_copy,
        "---\nname: todo-solver\ndescription: Workspace\n---\nWORKSPACE",
    )
    .unwrap();
    local_skill(
        &config,
        "todo-solver",
        "---\nname: todo-solver\ndescription: Global\n---\nGLOBAL",
    );
    assert_eq!(
        Resources::new(config)
            .invoke_manual("todo-solver")
            .unwrap()
            .text,
        "GLOBAL"
    );
}

#[test]
fn a_mismatched_local_bundle_name_does_not_restore_the_builtin() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(
        &config,
        "todo-solver",
        "---\nname: another-name\ndescription: Mismatched\n---\nBODY",
    );
    let resources = Resources::new(config);
    assert!(resources.invoke_manual("todo-solver").is_err());
    assert!(
        resources
            .skill_inventory()
            .unwrap()
            .iter()
            .any(|skill| skill.name == "todo-solver"
                && skill.description.contains("must match its directory"))
    );
}

#[tokio::test]
async fn settings_invocation_matches_the_agent_catalog_not_just_preferences() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    local_skill(
        &config,
        "agent-skill",
        "---\nname: agent-skill\ndescription: Available to the agent\n---\nBODY",
    );
    config.skills.insert(
        "todo-solver".into(),
        SkillPreference {
            enabled: true,
            user_visible: true,
            agent_visible: true,
        },
    );
    let resources = Resources::new(config.clone());
    let environment = FakeEnvironment::default();
    let listed: serde_json::Value = serde_json::from_str(
        &resources
            .execute(
                json!({"action":"list"}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let snapshot = spore_harness::settings::inventory(&config);
    for skill in resources.skill_inventory().unwrap() {
        let key = format!("skills.{}.invocation", skill.name);
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        let listed = listed["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == skill.name);
        assert_eq!(entry.value == "agent", listed, "{}", skill.name);
        assert_eq!(entry.kind, "read-only");
        assert!(entry.restriction.is_some());
    }
    let blocked = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "skills.todo-solver.invocation")
        .unwrap();
    assert_eq!(
        blocked.value, "manual",
        "visibility cannot override frontmatter"
    );
    let update = spore_protocol::settings::Update {
        revision: 0,
        changes: std::collections::BTreeMap::from([(
            "skills.todo-solver.invocation".into(),
            json!("agent"),
        )]),
    };
    assert!(
        update.validate().is_err(),
        "runtime metadata is not writable"
    );
}

#[test]
fn saved_visibility_does_not_misreport_current_invocation() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    spore_harness::state::ensure_layout(&config.state_dir).unwrap();
    config
        .save_yaml(&config.state_dir.join("config.yml"))
        .unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    store
        .apply(&spore_protocol::settings::Update {
            revision: 0,
            changes: std::collections::BTreeMap::from([(
                "skills.bug-analysis.agent_visible".into(),
                json!(true),
            )]),
        })
        .unwrap();
    let snapshot = store.snapshot(&config).unwrap();
    let preference = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "skills.bug-analysis.agent_visible")
        .unwrap();
    assert_eq!(preference.saved, Some(json!(true)));
    let access = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "skills.bug-analysis.invocation")
        .unwrap();
    assert_eq!(access.value, "manual");
    assert!(access.saved.is_none());
    let restarted = Config::load(&config.state_dir.join("config.yml")).unwrap();
    assert!(
        Resources::new(restarted)
            .skill_inventory()
            .unwrap()
            .iter()
            .find(|skill| skill.name == "bug-analysis")
            .unwrap()
            .model_invocable
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_local_copy_cannot_silently_restore_the_builtin() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    local_skill(
        &config,
        "todo-solver",
        "---\nname: todo-solver\ndescription: Local\n---\nBODY",
    );
    let path = config.state_dir.join("skills/todo-solver/SKILL.md");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(root.path().join("missing"), &path).unwrap();
    let resources = Resources::new(config);
    assert!(resources.invoke_manual("todo-solver").is_err());
    assert!(resources.invoke_manual("format-commit").is_ok());
}

#[test]
fn ste_writing_references_stay_identical_across_skills() {
    let skills = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let mut copies: Vec<_> = std::fs::read_dir(&skills)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|directory| directory.join("references/STE_WRITING.md").is_file())
        .map(|directory| {
            let text =
                std::fs::read_to_string(directory.join("references/STE_WRITING.md")).unwrap();
            (directory.file_name().unwrap().to_owned(), text)
        })
        .collect();
    copies.sort();
    assert_eq!(copies.len(), 8, "{copies:?}");
    let (canonical_name, canonical) = &copies[0];
    for (name, text) in &copies[1..] {
        assert_eq!(text, canonical, "{name:?} diverged from {canonical_name:?}");
    }
}
