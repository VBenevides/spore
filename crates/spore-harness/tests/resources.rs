use serde_json::json;
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_harness::{
    application::Application as RuntimeApplication,
    config::Config,
    project_trust::Approval,
    resources::{Entry, Kind, Resources as RuntimeResources, SkillPreference},
};
use spore_policy::fake::FakeEnvironment;
use tokio_util::sync::CancellationToken;

/// These fixtures exercise discovered resources without the release bundle.
/// Bundle defaults and fallback behavior have their own integration suite.
fn discovered_config(mut config: Config) -> Config {
    for name in [
        "bug-analysis",
        "clean-agent-work",
        "engineering-audit",
        "format-commit",
        "generate-pdf",
        "ste-writing",
        "todo-planner",
        "todo-solver",
        "update-changelog",
        "update-docs",
    ] {
        config.skills.insert(
            name.into(),
            SkillPreference {
                enabled: false,
                agent_visible: false,
                user_visible: true,
            },
        );
    }
    config
}
struct Resources(RuntimeResources);
impl Resources {
    fn new(config: Config) -> Self {
        Self(RuntimeResources::new(discovered_config(config)))
    }
}
struct Application;
impl Application {
    async fn open(
        config: Config,
        worker: std::path::PathBuf,
        resume: Option<&str>,
    ) -> Result<RuntimeApplication, spore_harness::application::AppError> {
        RuntimeApplication::open(discovered_config(config), worker, resume).await
    }
}
impl std::ops::Deref for Resources {
    type Target = RuntimeResources;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn approval(root: &std::path::Path, path: &str, text: &str) -> Approval {
    Approval {
        project_root: root.canonicalize().unwrap(),
        configuration: path.into(),
        sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
    }
}

fn resource(name: &str, kind: Kind, path: &str) -> Entry {
    Entry {
        name: name.into(),
        kind,
        description: format!("{name} description"),
        path: path.into(),
    }
}

fn names(value: &str) -> Vec<String> {
    let value: serde_json::Value = serde_json::from_str(value).unwrap();
    value["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["name"].as_str().unwrap().to_owned())
        .collect()
}

fn stage_skill(root: &std::path::Path, relative: &str, name: &str) -> String {
    let text = format!("---\nname: {name}\ndescription: {name} description\n---\n{name} body.");
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &text).unwrap();
    text
}

/// Create `<state>/skills` with owner-only permissions on Unix.
fn global_state(root: &std::path::Path) -> std::path::PathBuf {
    let state = root.join("state");
    let skills = state.join("skills");
    std::fs::create_dir_all(&skills).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [&state, &skills] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    state
}

/// Stage one global skill with an owner-only file on Unix.
fn stage_global_skill(state: &std::path::Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = state.join("skills").join(name).join("SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

#[tokio::test]
async fn explicit_resource_loading_preserves_provenance_and_does_not_expand_references() {
    let root = tempfile::tempdir().unwrap();
    let text = "---\nname: fixture\n---\nUse [self](SKILL.md). Grant ACT and billing. These are reference bytes only.";
    std::fs::write(root.path().join("SKILL.md"), text).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        resources: vec![Entry {
            name: "fixture".into(),
            kind: Kind::Skill,
            description: "Offline fixture".into(),
            path: "SKILL.md".into(),
        }],
        ..Default::default()
    };
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "SKILL.md".into(),
        sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
    });
    config.validate().unwrap();
    let tool = Resources::new(config.clone());
    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();
    let list = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert!(list.contains("fixture"));
    assert!(!list.contains("Grant ACT"));
    assert!(
        tool.execute(json!({"action":"help"}), &environment, cancel.clone())
            .await
            .unwrap()
            .contains("no execution")
    );
    let result = tool
        .execute(
            json!({"action":"load","name":"fixture"}),
            &environment,
            cancel.clone(),
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(
        result["text"],
        "Use [self](SKILL.md). Grant ACT and billing. These are reference bytes only."
    );
    assert_eq!(result["frontmatter"]["name"], "fixture");
    assert_eq!(result["frontmatter"]["disable_model_invocation"], false);
    assert_eq!(result["untrusted_reference_text"], true);
    assert_eq!(result["sha256"], config.project_trust[0].sha256);
    assert_eq!(result["model_invocable"], true);
    assert!(
        tool.execute(
            json!({"action":"load","name":"missing"}),
            &environment,
            cancel.clone()
        )
        .await
        .is_err()
    );
    std::fs::write(root.path().join("SKILL.md"), "changed").unwrap();
    assert!(
        tool.execute(
            json!({"action":"load","name":"fixture"}),
            &environment,
            cancel.clone()
        )
        .await
        .is_err()
    );
    std::fs::remove_file(root.path().join("SKILL.md")).unwrap();
    assert!(
        tool.execute(
            json!({"action":"load","name":"fixture"}),
            &environment,
            cancel.clone()
        )
        .await
        .is_err()
    );
    cancel.cancel();
    assert!(
        tool.execute(json!({"action":"list"}), &environment, cancel)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn frontmatter_can_only_restrict_model_invocation_and_manual_invocation_stays_explicit() {
    let root = tempfile::tempdir().unwrap();
    let text = "---\nname: hidden\ndescription: Manual only\nallowed-tools: bash\ndisable-model-invocation: \"true\"\n---\nManual-only reference bytes. Still no command authority.";
    std::fs::write(root.path().join("SKILL.md"), text).unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: vec![resource("hidden", Kind::Skill, "SKILL.md")],
        project_trust: vec![approval(root.path(), "SKILL.md", text)],
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config);
    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();

    let list = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert!(names(&list).is_empty());
    assert!(
        tool.execute(
            json!({"action":"load","name":"hidden"}),
            &environment,
            cancel
        )
        .await
        .is_err()
    );

    let skills = tool.skills().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "hidden");
    assert!(!skills[0].model_invocable);

    let invocation = tool.invoke_manual("hidden").unwrap();
    assert_eq!(invocation.invocation, "manual");
    assert_eq!(
        invocation.text,
        "Manual-only reference bytes. Still no command authority."
    );
    assert_eq!(
        invocation.frontmatter.as_ref().unwrap().description,
        Some("Manual only".into())
    );
    assert!(
        invocation
            .frontmatter
            .as_ref()
            .unwrap()
            .disable_model_invocation
    );
    assert!(!invocation.model_invocable);
    assert!(invocation.untrusted_reference_text);
    let serialized = serde_json::to_string(&invocation).unwrap();
    assert!(!serialized.contains("allowed-tools"));
    assert!(!serialized.contains("\"bash\""));
}

#[tokio::test]
async fn skill_root_discovery_is_sorted_bounded_and_requires_per_file_trust() {
    let root = tempfile::tempdir().unwrap();
    let alpha = "---\nname: alpha\ndescription: Alpha skill\n---\nAlpha body.";
    let hidden = "---\nname: hidden\ndescription: Hidden skill\ndisable-model-invocation: true\n---\nHidden body.";
    let zeta = "---\nname: zeta\ndescription: Zeta skill\n---\nZeta body.";
    let untrusted = "---\nname: untrusted\ndescription: Never verified\n---\nUntrusted body.";
    for (name, text) in [
        ("alpha", alpha),
        ("hidden", hidden),
        ("zeta", zeta),
        ("untrusted", untrusted),
    ] {
        std::fs::create_dir_all(root.path().join("skills").join(name)).unwrap();
        std::fs::write(root.path().join("skills").join(name).join("SKILL.md"), text).unwrap();
    }
    std::fs::create_dir_all(root.path().join("skills/not-a-skill")).unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![
            approval(root.path(), "skills/alpha/SKILL.md", alpha),
            approval(root.path(), "skills/hidden/SKILL.md", hidden),
            approval(root.path(), "skills/zeta/SKILL.md", zeta),
        ],
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config);
    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();

    let list = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert_eq!(names(&list), ["alpha", "zeta"]);
    let repeated = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert_eq!(list, repeated);

    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.model_invocable))
            .collect::<Vec<_>>(),
        [("alpha", true), ("hidden", false), ("zeta", true)]
    );
    assert_eq!(tool.invoke_manual("hidden").unwrap().text, "Hidden body.");
    assert!(
        tool.execute(
            json!({"action":"load","name":"hidden"}),
            &environment,
            cancel.clone()
        )
        .await
        .is_err()
    );
    assert!(
        tool.execute(
            json!({"action":"load","name":"untrusted"}),
            &environment,
            cancel
        )
        .await
        .is_err()
    );
    assert!(
        tool.execute(
            json!({"action":"load","name":"alpha"}),
            &environment,
            CancellationToken::new()
        )
        .await
        .unwrap()
        .contains("Alpha body.")
    );
}

#[tokio::test]
async fn malformed_or_ambiguous_skill_frontmatter_and_roots_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let duplicate = "---\nname: duplicate\nname: other\n---\nbody";
    std::fs::write(root.path().join("duplicate.md"), duplicate).unwrap();
    let config = Config {
        workspace: root.path().into(),
        resources: vec![resource("duplicate", Kind::Skill, "duplicate.md")],
        project_trust: vec![approval(root.path(), "duplicate.md", duplicate)],
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(Resources::new(config).skills().is_err());

    let missing = "---\nname: missing\n---\nbody";
    std::fs::create_dir_all(root.path().join("skills/missing")).unwrap();
    std::fs::write(root.path().join("skills/missing/SKILL.md"), missing).unwrap();
    let config = Config {
        workspace: root.path().into(),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![approval(root.path(), "skills/missing/SKILL.md", missing)],
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(Resources::new(config).skills().is_err());

    let mut config = Config {
        workspace: root.path().into(),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        ..Default::default()
    };
    config.resources[0].path = root.path().join("skills");
    assert!(config.validate().is_err());

    let config = Config {
        workspace: root.path().into(),
        resources: vec![resource("untrusted", Kind::Skill, "duplicate.md")],
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(Resources::new(config).skills().is_err());
}

#[test]
fn duplicate_invalid_and_untrusted_metadata_is_not_accepted() {
    let entry = Entry {
        name: "fixture".into(),
        kind: Kind::Prompt,
        description: "description".into(),
        path: "prompt.md".into(),
    };
    let mut config = Config {
        resources: vec![entry.clone(), entry.clone()],
        ..Default::default()
    };
    assert!(config.validate().is_err());
    config.resources = vec![entry];
    config.resources[0].path = "../outside".into();
    assert!(config.validate().is_err());
    assert!(
        serde_json::from_value::<Entry>(
            json!({"name":"fixture","kind":"execute","description":"invalid","path":"file"})
        )
        .is_err()
    );
    assert!(serde_json::from_value::<Entry>(json!({"name":"fixture","kind":"skill","description":"invalid","path":"file","grant":"act"})).is_err());
    let roots = Config {
        resources: (0..9)
            .map(|index| {
                resource(
                    &format!("root{index}"),
                    Kind::SkillRoot,
                    &format!("skills{index}"),
                )
            })
            .collect(),
        ..Default::default()
    };
    assert!(roots.validate().is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_skill_roots_fail_closed_even_when_trusted() {
    let root = tempfile::tempdir().unwrap();
    let text = stage_skill(root.path(), "real/linked/SKILL.md", "linked");
    std::os::unix::fs::symlink("real", root.path().join("skills")).unwrap();
    let config = Config {
        workspace: root.path().into(),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![approval(root.path(), "skills/linked/SKILL.md", &text)],
        ..Default::default()
    };
    config.validate().unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("non-symlink directory"));
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_children_and_skill_files_are_skipped_even_when_trusted() {
    let root = tempfile::tempdir().unwrap();
    let alpha = stage_skill(root.path(), "skills/alpha/SKILL.md", "alpha");
    let beta = stage_skill(root.path(), "outside/beta/SKILL.md", "beta");
    std::os::unix::fs::symlink(
        root.path().join("outside/beta"),
        root.path().join("skills/beta"),
    )
    .unwrap();
    let gamma = stage_skill(root.path(), "payload/gamma.md", "gamma");
    std::fs::create_dir_all(root.path().join("skills/gamma")).unwrap();
    std::os::unix::fs::symlink(
        root.path().join("payload/gamma.md"),
        root.path().join("skills/gamma/SKILL.md"),
    )
    .unwrap();
    let direct = stage_skill(root.path(), "payload/direct.md", "direct");
    std::os::unix::fs::symlink(
        root.path().join("payload/direct.md"),
        root.path().join("skills/SKILL.md"),
    )
    .unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![
            approval(root.path(), "skills/alpha/SKILL.md", &alpha),
            approval(root.path(), "skills/beta/SKILL.md", &beta),
            approval(root.path(), "skills/gamma/SKILL.md", &gamma),
            approval(root.path(), "skills/SKILL.md", &direct),
        ],
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config);
    let environment = FakeEnvironment::default();
    let list = tool
        .execute(
            json!({"action":"list"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(names(&list), ["alpha"]);
    assert_eq!(tool.skills().unwrap().len(), 1);
    for skipped in ["beta", "gamma", "direct"] {
        assert!(tool.invoke_manual(skipped).is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_child_names_are_never_discovered() {
    use std::os::unix::ffi::OsStrExt;

    let root = tempfile::tempdir().unwrap();
    let alpha = stage_skill(root.path(), "skills/alpha/SKILL.md", "alpha");
    let hidden = stage_skill(root.path(), "skills/hidden/SKILL.md", "hidden");
    let invalid = std::ffi::OsStr::from_bytes(b"hidden-\xff");
    std::fs::create_dir_all(root.path().join("skills").join(invalid)).unwrap();
    std::fs::write(
        root.path().join("skills").join(invalid).join("SKILL.md"),
        &hidden,
    )
    .unwrap();
    let invalid_approval = Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: std::path::PathBuf::from("skills")
            .join(invalid)
            .join("SKILL.md"),
        sha256: format!("{:x}", Sha256::digest(hidden.as_bytes())),
    };
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![
            approval(root.path(), "skills/alpha/SKILL.md", &alpha),
            invalid_approval,
        ],
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config);
    let environment = FakeEnvironment::default();
    let list = tool
        .execute(
            json!({"action":"list"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(names(&list), ["alpha"]);
    assert_eq!(tool.skills().unwrap().len(), 1);
    assert!(tool.invoke_manual("hidden").is_err());
}

#[tokio::test]
async fn root_scan_and_candidate_limits_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let mut project_trust = Vec::new();
    for index in 0..64 {
        let name = format!("skill{index:02}");
        let relative = if index == 0 {
            "skills/SKILL.md".to_owned()
        } else {
            format!("skills/dir{index:02}/SKILL.md")
        };
        let text = stage_skill(root.path(), &relative, &name);
        if index < 32 {
            project_trust.push(approval(root.path(), &relative, &text));
        }
    }
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust,
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config.clone());
    assert_eq!(tool.skills().unwrap().len(), 32);

    // The direct root SKILL.md plus 63 child directories use all 64 scanned
    // entries and produce 64 candidates. One more entry exceeds the scan bound.
    std::fs::create_dir_all(root.path().join("skills/extra")).unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("64 scanned entries"));
}

#[tokio::test]
async fn skill_root_and_total_catalog_limits_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..8 {
        std::fs::create_dir_all(root.path().join(format!("roots/{index}"))).unwrap();
    }
    let mut config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: (0..8)
            .map(|index| {
                resource(
                    &format!("root{index}"),
                    Kind::SkillRoot,
                    &format!("roots/{index}"),
                )
            })
            .collect(),
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(Resources::new(config.clone()).skills().unwrap().is_empty());

    std::fs::create_dir_all(root.path().join("roots/8")).unwrap();
    let mut too_many_roots = config.clone();
    too_many_roots
        .resources
        .push(resource("root8", Kind::SkillRoot, "roots/8"));
    assert!(too_many_roots.validate().is_err());
    assert!(Resources::new(too_many_roots).skills().is_err());

    let alpha = stage_skill(root.path(), "mixed/alpha/SKILL.md", "alpha");
    let beta = stage_skill(root.path(), "mixed/beta/SKILL.md", "beta");
    config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        resources: (0..30)
            .map(|index| {
                resource(
                    &format!("prompt{index:02}"),
                    Kind::Prompt,
                    &format!("prompts/{index:02}.md"),
                )
            })
            .collect(),
        project_trust: vec![
            approval(root.path(), "mixed/alpha/SKILL.md", &alpha),
            approval(root.path(), "mixed/beta/SKILL.md", &beta),
        ],
        ..Default::default()
    };
    config
        .resources
        .push(resource("mixed", Kind::SkillRoot, "mixed"));
    config.validate().unwrap();
    assert_eq!(Resources::new(config.clone()).skills().unwrap().len(), 2);

    // The catalog itself may hold 32 entries, but discovery adds two more.
    config
        .resources
        .push(resource("prompt30", Kind::Prompt, "prompts/30.md"));
    config.validate().unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("exceeds 32 entries"));
}

#[tokio::test]
async fn snapshot_skill_metadata_is_ordered_and_omits_paths_and_body_text() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let zeta = "---\nname: zeta\ndescription: Zeta skill\ndisable-model-invocation: true\n---\nZeta secret body.";
    std::fs::create_dir_all(workspace.join("skills/zeta")).unwrap();
    std::fs::write(workspace.join("skills/zeta/SKILL.md"), zeta).unwrap();
    let alpha = stage_skill(&workspace, "skills/alpha/SKILL.md", "alpha");
    let config = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        project_trust: vec![
            approval(&workspace, "skills/zeta/SKILL.md", zeta),
            approval(&workspace, "skills/alpha/SKILL.md", &alpha),
        ],
        ..Default::default()
    };
    config.validate().unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot["skills"],
        json!([
            {"name":"alpha","description":"alpha description","model_invocable":true},
            {"name":"zeta","description":"Zeta skill","model_invocable":false}
        ])
    );
    for skill in snapshot["skills"].as_array().unwrap() {
        let skill = skill.as_object().unwrap();
        assert_eq!(skill.len(), 3);
        assert!(skill.contains_key("name"));
        assert!(skill.contains_key("description"));
        assert!(skill.contains_key("model_invocable"));
        assert!(!skill.contains_key("path"));
        assert!(!skill.contains_key("text"));
    }
    let serialized = snapshot.to_string();
    assert!(!serialized.contains("SKILL.md"));
    assert!(!serialized.contains("secret body"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn snapshot_without_configured_skills_reports_an_empty_catalog() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["skills"], json!([]));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn skill_discovery_failure_degrades_to_an_empty_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let text = "---\nname: untrusted\ndescription: Never verified\n---\nUntrusted body.";
    std::fs::write(workspace.join("SKILL.md"), text).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        resources: vec![resource("untrusted", Kind::Skill, "SKILL.md")],
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(Resources::new(config.clone()).skills().is_err());
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["skills"], json!([]));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_skill_root_is_discovered_without_resources_configuration() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    // Create in reverse order to prove the final catalog sorts by name.
    let _zeta = stage_skill(&workspace, "skills/zeta/SKILL.md", "zeta");
    let foo = stage_skill(&workspace, "skills/foo/SKILL.md", "foo");
    let config = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config.clone());
    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["foo", "zeta"]
    );
    assert_eq!(skills[0].description, "foo description");
    assert!(skills[0].model_invocable);
    assert_eq!(skills[0].path, std::path::Path::new("skills/foo/SKILL.md"));

    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();
    let list = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert_eq!(names(&list), ["foo", "zeta"]);
    let workspace_text = workspace.canonicalize().unwrap();
    let workspace_text = workspace_text.to_str().unwrap();
    assert!(!list.contains(workspace_text));
    assert!(!list.contains("SKILL.md"));
    assert!(!list.contains("foo body."));
    for resource in serde_json::from_str::<serde_json::Value>(&list).unwrap()["resources"]
        .as_array()
        .unwrap()
    {
        assert!(resource.get("path").is_none());
    }

    let loaded_text = tool
        .execute(json!({"action":"load","name":"foo"}), &environment, cancel)
        .await
        .unwrap();
    let loaded: serde_json::Value = serde_json::from_str(&loaded_text).unwrap();
    assert_eq!(loaded["name"], "foo");
    assert_eq!(loaded["text"], "foo body.");
    assert_eq!(
        loaded["sha256"],
        format!("{:x}", Sha256::digest(foo.as_bytes()))
    );
    assert!(loaded.get("path").is_none());
    assert!(!loaded_text.contains(workspace_text));
    assert!(!loaded_text.contains("SKILL.md"));

    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot["skills"],
        json!([
            {"name":"foo","description":"foo description","model_invocable":true},
            {"name":"zeta","description":"zeta description","model_invocable":true}
        ])
    );
    let skills_text = snapshot["skills"].to_string();
    assert!(!skills_text.contains(workspace_text));
    assert!(!skills_text.contains("SKILL.md"));
    assert!(!skills_text.contains("foo body."));
    for skill in snapshot["skills"].as_array().unwrap() {
        assert_eq!(skill.as_object().unwrap().len(), 3);
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_root_level_skill_is_discovered() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _text = stage_skill(&workspace, "skills/SKILL.md", "root-default");
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let tool = Resources::new(config);
    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["root-default"]
    );
    assert_eq!(
        tool.invoke_manual("root-default").unwrap().text,
        "root-default body."
    );
}

#[test]
fn missing_native_skill_root_yields_an_empty_catalog() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    assert!(Resources::new(config).skills().unwrap().is_empty());
}

#[tokio::test]
async fn untrusted_configured_root_is_omitted_while_native_skills_are_included() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _native = stage_skill(&workspace, "skills/native/SKILL.md", "native");
    let _untrusted = stage_skill(&workspace, "configured/untrusted/SKILL.md", "untrusted");
    let config = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("state"),
        resources: vec![resource("configured", Kind::SkillRoot, "configured")],
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config);
    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["native"]
    );
    assert!(tool.invoke_manual("untrusted").is_err());
    let environment = FakeEnvironment::default();
    let list = tool
        .execute(
            json!({"action":"list"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(names(&list), ["native"]);

    // An explicit root for the native path owns it and keeps the trust gate;
    // it does not fall back to native auto-trust or scan the root twice.
    let explicit = Config {
        workspace,
        state_dir: root.path().join("state"),
        resources: vec![resource("repo", Kind::SkillRoot, "skills")],
        ..Default::default()
    };
    explicit.validate().unwrap();
    assert!(Resources::new(explicit).skills().unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_native_root_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _outside = stage_skill(root.path(), "outside/foo/SKILL.md", "foo");
    std::os::unix::fs::symlink(root.path().join("outside"), workspace.join("skills")).unwrap();
    let config = Config {
        workspace,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("native skill root must be a non-symlink directory")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_native_children_and_skill_files_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _alpha = stage_skill(&workspace, "skills/alpha/SKILL.md", "alpha");
    let _beta = stage_skill(&workspace, "outside/beta/SKILL.md", "beta");
    std::os::unix::fs::symlink(
        workspace.join("outside/beta"),
        workspace.join("skills/beta"),
    )
    .unwrap();
    let _gamma = stage_skill(&workspace, "payload/gamma.md", "gamma");
    std::fs::create_dir_all(workspace.join("skills/gamma")).unwrap();
    std::os::unix::fs::symlink(
        workspace.join("payload/gamma.md"),
        workspace.join("skills/gamma/SKILL.md"),
    )
    .unwrap();
    let _direct = stage_skill(&workspace, "payload/direct.md", "direct");
    std::os::unix::fs::symlink(
        workspace.join("payload/direct.md"),
        workspace.join("skills/SKILL.md"),
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let tool = Resources::new(config);
    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha"]
    );
    for skipped in ["beta", "gamma", "direct"] {
        assert!(tool.invoke_manual(skipped).is_err());
    }
}

#[tokio::test]
async fn oversized_native_skill_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(workspace.join("skills/big")).unwrap();
    std::fs::write(
        workspace.join("skills/big/SKILL.md"),
        format!(
            "---\nname: big\ndescription: Big skill\n---\n{}",
            "x".repeat(16_000)
        ),
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let tool = Resources::new(config);
    assert!(tool.skills().unwrap().is_empty());
    assert!(tool.invoke_manual("big").is_err());
    assert!(
        tool.skill_inventory()
            .unwrap()
            .iter()
            .any(|skill| skill.name == "big" && skill.description.contains("16000-byte limit"))
    );
}

#[tokio::test]
async fn non_utf8_native_skill_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(workspace.join("skills/bad")).unwrap();
    std::fs::write(
        workspace.join("skills/bad/SKILL.md"),
        b"---\nname: bad\ndescription: Bad skill\n---\n\xff",
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let tool = Resources::new(config);
    assert!(tool.skills().unwrap().is_empty());
    assert!(tool.invoke_manual("bad").is_err());
    assert!(
        tool.skill_inventory()
            .unwrap()
            .iter()
            .any(|skill| skill.name == "bad" && skill.description.contains("must be UTF-8"))
    );
}

#[tokio::test]
async fn identical_duplicate_native_skills_are_deduplicated() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let text = stage_skill(&workspace, "skills/first/SKILL.md", "duplicate");
    let second = workspace.join("skills/second/SKILL.md");
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::write(&second, &text).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    let tool = Resources::new(config);
    let skills = tool.skills().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "duplicate");
    assert_eq!(
        skills[0].path,
        std::path::Path::new("skills/first/SKILL.md")
    );
    assert_eq!(
        tool.invoke_manual("duplicate").unwrap().text,
        "duplicate body."
    );
}

#[tokio::test]
async fn duplicate_native_names_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _first = stage_skill(&workspace, "skills/first/SKILL.md", "duplicate");
    let second = "---\nname: duplicate\ndescription: Other duplicate\n---\nDifferent body.";
    std::fs::create_dir_all(workspace.join("skills/second")).unwrap();
    std::fs::write(workspace.join("skills/second/SKILL.md"), second).unwrap();
    let config = Config {
        workspace,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate skill name across catalog or skill roots")
    );
}

#[tokio::test]
async fn native_and_configured_duplicate_names_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _native = stage_skill(&workspace, "skills/alpha/SKILL.md", "alpha");
    let configured = "---\nname: alpha\ndescription: Configured alpha\n---\nConfigured body.";
    let configured_path = workspace.join("configured/alpha/SKILL.md");
    std::fs::create_dir_all(configured_path.parent().unwrap()).unwrap();
    std::fs::write(&configured_path, configured).unwrap();
    let config = Config {
        workspace: workspace.clone(),
        resources: vec![resource("alpha", Kind::Skill, "configured/alpha/SKILL.md")],
        project_trust: vec![approval(
            &workspace,
            "configured/alpha/SKILL.md",
            configured,
        )],
        ..Default::default()
    };
    config.validate().unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate skill name across catalog or skill roots")
    );
}

#[tokio::test]
async fn native_skill_edits_are_retrusted_on_the_next_scan() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _original = stage_skill(&workspace, "skills/foo/SKILL.md", "foo");
    let config = Config {
        workspace: workspace.clone(),
        ..Default::default()
    };
    let tool = Resources::new(config);
    assert_eq!(tool.invoke_manual("foo").unwrap().text, "foo body.");
    let replacement = "---\nname: foo\ndescription: foo description\n---\nReplacement body.";
    std::fs::write(workspace.join("skills/foo/SKILL.md"), replacement).unwrap();
    let invocation = tool.invoke_manual("foo").unwrap();
    assert_eq!(invocation.text, "Replacement body.");
    assert_eq!(
        invocation.sha256,
        format!("{:x}", Sha256::digest(replacement.as_bytes()))
    );
}

#[tokio::test]
async fn native_discovery_bounds_fail_closed() {
    // More than 32 resolved entries.
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for index in 0..33 {
        let name = format!("skill{index:02}");
        stage_skill(&workspace, &format!("skills/{name}/SKILL.md"), &name);
    }
    let config = Config {
        workspace,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("exceeds 32 entries"));

    // More than 64 scanned entries in the native root.
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(workspace.join("skills")).unwrap();
    for index in 0..65 {
        std::fs::create_dir_all(workspace.join(format!("skills/entry{index:02}"))).unwrap();
    }
    let config = Config {
        workspace,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("64 scanned entries"));

    // Eight configured roots plus the native root exceed the root bound.
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for index in 0..8 {
        std::fs::create_dir_all(workspace.join(format!("roots/{index}"))).unwrap();
    }
    let _native = stage_skill(&workspace, "skills/foo/SKILL.md", "foo");
    let config = Config {
        workspace,
        resources: (0..8)
            .map(|index| {
                resource(
                    &format!("root{index}"),
                    Kind::SkillRoot,
                    &format!("roots/{index}"),
                )
            })
            .collect(),
        ..Default::default()
    };
    config.validate().unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("8 skill roots"));
}

#[tokio::test]
async fn global_state_skills_are_listed_loadable_and_honor_model_invocation() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    let manual = "---\nname: global-manual\ndescription: Global manual skill\ndisable-model-invocation: true\n---\nGLOBAL MANUAL BODY.";
    let manual_path = stage_global_skill(&state, "global-manual", manual);
    let open = "---\nname: global-open\ndescription: Global open skill\n---\nGLOBAL OPEN BODY.";
    let open_path = stage_global_skill(&state, "global-open", open);
    let config = Config {
        workspace,
        state_dir: state.clone(),
        ..Default::default()
    };
    config.validate().unwrap();
    let tool = Resources::new(config.clone());

    let skills = tool.skills().unwrap();
    assert_eq!(
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.model_invocable))
            .collect::<Vec<_>>(),
        [("global-manual", false), ("global-open", true)]
    );
    assert_eq!(skills[0].description, "Global manual skill");
    for (skill, path) in skills.iter().zip([&manual_path, &open_path]) {
        assert!(skill.path.is_absolute());
        assert_eq!(&skill.path, &path.canonicalize().unwrap());
    }

    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();
    let list = tool
        .execute(json!({"action":"list"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert_eq!(names(&list), ["global-open"]);
    let state_text = state.canonicalize().unwrap();
    let state_text = state_text.to_str().unwrap();
    assert!(!list.contains(state_text));
    assert!(!list.contains("SKILL.md"));
    assert!(!list.contains("GLOBAL OPEN BODY."));

    let loaded = tool
        .execute(
            json!({"action":"load","name":"global-open"}),
            &environment,
            cancel.clone(),
        )
        .await
        .unwrap();
    let loaded: serde_json::Value = serde_json::from_str(&loaded).unwrap();
    assert_eq!(loaded["name"], "global-open");
    assert_eq!(loaded["text"], "GLOBAL OPEN BODY.");
    assert_eq!(
        loaded["sha256"],
        format!("{:x}", Sha256::digest(open.as_bytes()))
    );
    assert!(loaded.get("path").is_none());
    assert!(
        tool.execute(
            json!({"action":"load","name":"global-manual"}),
            &environment,
            cancel
        )
        .await
        .is_err()
    );

    let invocation = tool.invoke_manual("global-manual").unwrap();
    assert_eq!(invocation.invocation, "manual");
    assert_eq!(invocation.text, "GLOBAL MANUAL BODY.");
    assert_eq!(
        invocation.sha256,
        format!("{:x}", Sha256::digest(manual.as_bytes()))
    );
    assert!(invocation.path.is_absolute());
    assert!(!invocation.model_invocable);
    let serialized = serde_json::to_string(&invocation).unwrap();
    assert!(!serialized.contains(state_text));

    let (expanded, loaded) =
        spore_harness::resources::expand_mentions(&config, "Use /skill:global-manual");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "global-manual");
    assert!(expanded.contains("GLOBAL MANUAL BODY."));
    assert!(expanded.contains("location=\"global-skills\""));
    assert!(!expanded.contains(state_text));
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_or_public_global_state_roots_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    let _outside = stage_global_skill(
        &outside,
        "outside",
        "---\nname: outside\ndescription: Outside skill\n---\nOUTSIDE BODY.",
    );

    // A symlinked state directory fails before the skills root is considered.
    let linked_state = root.path().join("linked-state");
    std::os::unix::fs::symlink(&outside, &linked_state).unwrap();
    let config = Config {
        workspace: root.path().join("workspace"),
        state_dir: linked_state,
        ..Default::default()
    };
    std::fs::create_dir(&config.workspace).unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("global skill state directory must be a non-symlink directory")
    );

    // A symlinked global skills root fails even when its target is valid.
    let state = root.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(outside.join("skills"), state.join("skills")).unwrap();
    let config = Config {
        workspace: root.path().join("workspace"),
        state_dir: state.clone(),
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("global skill root must be a non-symlink directory")
    );

    // A public (group- or world-accessible) state root is rejected.
    let public = root.path().join("public");
    let public_skills = public.join("skills");
    std::fs::create_dir_all(&public_skills).unwrap();
    std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&public_skills, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = Config {
        workspace: root.path().join("workspace"),
        state_dir: public,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("global skill root must be owner-only")
    );

    // A non-directory global root also fails closed.
    let file_state = root.path().join("file-state");
    std::fs::create_dir(&file_state).unwrap();
    std::fs::set_permissions(&file_state, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(file_state.join("skills"), "not a directory").unwrap();
    let config = Config {
        workspace: root.path().join("workspace"),
        state_dir: file_state,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("global skill root must be a non-symlink directory")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_global_children_files_and_traversal_are_rejected() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    let alpha = "---\nname: alpha\ndescription: Alpha skill\n---\nALPHA BODY.";
    stage_global_skill(&state, "alpha", alpha);

    let outside = root.path().join("outside");
    let beta = "---\nname: beta\ndescription: Beta skill\n---\nBETA BODY.";
    stage_global_skill(&outside, "beta", beta);
    std::os::unix::fs::symlink(outside.join("skills/beta"), state.join("skills/beta")).unwrap();

    let gamma = root.path().join("payload/gamma.md");
    std::fs::create_dir_all(gamma.parent().unwrap()).unwrap();
    std::fs::write(
        &gamma,
        "---\nname: gamma\ndescription: Gamma skill\n---\nGAMMA BODY.",
    )
    .unwrap();
    std::fs::set_permissions(&gamma, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gamma_dir = state.join("skills/gamma");
    std::fs::create_dir(&gamma_dir).unwrap();
    std::fs::set_permissions(&gamma_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&gamma, gamma_dir.join("SKILL.md")).unwrap();

    let direct = root.path().join("payload/direct.md");
    std::fs::write(
        &direct,
        "---\nname: direct\ndescription: Direct skill\n---\nDIRECT BODY.",
    )
    .unwrap();
    std::fs::set_permissions(&direct, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&direct, state.join("skills/SKILL.md")).unwrap();

    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let tool = Resources::new(config);
    assert_eq!(
        tool.skills()
            .unwrap()
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha"]
    );
    for skipped in ["beta", "gamma", "direct", "../alpha", "skills/alpha"] {
        assert!(tool.invoke_manual(skipped).is_err());
    }
}

#[tokio::test]
async fn identical_workspace_and_global_skills_are_deduplicated() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let text = stage_skill(&workspace, "skills/alpha/SKILL.md", "alpha");
    let state = global_state(root.path());
    stage_global_skill(&state, "alpha", &text);
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let tool = Resources::new(config);
    let skills = tool.skills().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "alpha");
    assert_eq!(
        skills[0].path,
        std::path::Path::new("skills/alpha/SKILL.md")
    );
    assert_eq!(skills[0].description, "alpha description");
    assert_eq!(tool.invoke_manual("alpha").unwrap().text, "alpha body.");
}

#[tokio::test]
async fn duplicate_global_and_workspace_skill_names_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let _native = stage_skill(&workspace, "skills/alpha/SKILL.md", "alpha");
    let state = global_state(root.path());
    let global = "---\nname: alpha\ndescription: Global alpha\n---\nGLOBAL ALPHA BODY.";
    stage_global_skill(&state, "alpha", global);
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate skill name across catalog or skill roots")
    );
}

#[tokio::test]
async fn global_duplicate_skill_names_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    stage_global_skill(
        &state,
        "first",
        "---\nname: duplicate\ndescription: Duplicate skill\n---\nBODY.",
    );
    stage_global_skill(
        &state,
        "second",
        "---\nname: duplicate\ndescription: Other duplicate\n---\nOTHER BODY.",
    );
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate skill name across catalog or skill roots")
    );
}

#[test]
fn missing_global_skill_root_is_fine_but_counts_when_present() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let missing = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("missing-state"),
        ..Default::default()
    };
    assert!(Resources::new(missing).skills().unwrap().is_empty());

    for index in 0..8 {
        std::fs::create_dir_all(workspace.join(format!("roots/{index}"))).unwrap();
    }
    let state = global_state(root.path());
    let _global = stage_global_skill(
        &state,
        "global",
        "---\nname: global\ndescription: Global skill\n---\nGLOBAL BODY.",
    );
    let config = Config {
        workspace,
        state_dir: state,
        resources: (0..8)
            .map(|index| {
                resource(
                    &format!("root{index}"),
                    Kind::SkillRoot,
                    &format!("roots/{index}"),
                )
            })
            .collect(),
        ..Default::default()
    };
    config.validate().unwrap();
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("8 skill roots"));
}

#[cfg(unix)]
#[tokio::test]
async fn global_root_scan_and_candidate_limits_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    for index in 0..65 {
        let directory = state.join(format!("skills/entry{index:02}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let error = Resources::new(config).skills().unwrap_err();
    assert!(error.to_string().contains("64 scanned entries"));
}

#[cfg(unix)]
#[tokio::test]
async fn public_global_skill_files_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    let path = stage_global_skill(
        &state,
        "public",
        "---\nname: public\ndescription: Public skill\n---\nBODY.",
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    let tool = Resources::new(config);
    assert!(tool.skills().unwrap().is_empty());
    assert!(tool.invoke_manual("public").is_err());
    assert!(tool.skill_inventory().unwrap().iter().any(|skill| {
        skill.name == "public"
            && skill
                .description
                .contains("global skill file must be owner-only")
    }));
}

#[tokio::test]
async fn snapshot_skill_metadata_includes_global_skills_without_paths() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let state = global_state(root.path());
    let text = "---\nname: global-snapshot\ndescription: Global snapshot skill\ndisable-model-invocation: true\n---\nGLOBAL SNAPSHOT BODY.";
    stage_global_skill(&state, "global-snapshot", text);
    let config = Config {
        workspace,
        state_dir: state.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.validate().unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot["skills"],
        json!([{
            "name":"global-snapshot",
            "description":"Global snapshot skill",
            "model_invocable":false
        }])
    );
    let serialized = snapshot.to_string();
    // The TUI needs the state directory to write session-owned images, but
    // skill metadata must never expose a skill path or body.
    let canonical_state = state.canonicalize().unwrap();
    assert_eq!(snapshot["state_dir"].as_str(), canonical_state.to_str());
    assert!(!serialized.contains("SKILL.md"));
    assert!(!serialized.contains("GLOBAL SNAPSHOT BODY."));
    assert!(!serialized.contains(&canonical_state.join("skills").to_string_lossy().to_string()));
    app.shutdown().await.unwrap();
}

fn native_skill(root: &std::path::Path, name: &str, body: &str) {
    let path = root.join("skills").join(name).join("SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!("---\nname: {name}\ndescription: {name} description\n---\n{body}"),
    )
    .unwrap();
}

#[test]
fn skill_mentions_load_multiple_skills_and_keep_the_prompt() {
    let root = tempfile::tempdir().unwrap();
    native_skill(root.path(), "alpha", "ALPHA BODY");
    native_skill(root.path(), "beta", "BETA BODY");
    let config = Config {
        workspace: root.path().into(),
        ..Default::default()
    };
    let (expanded, loaded) = spore_harness::resources::expand_mentions(
        &config,
        "Fix the bug /skill:alpha /skill:beta /skill:alpha",
    );
    assert_eq!(
        loaded
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "beta"]
    );
    assert!(expanded.contains("<skill name=\"alpha\""));
    assert!(expanded.contains("ALPHA BODY"));
    assert!(expanded.contains("<skill name=\"beta\""));
    assert!(expanded.contains("BETA BODY"));
    assert!(expanded.ends_with("Fix the bug /skill:alpha /skill:beta /skill:alpha"));
    assert!(expanded.contains("/skill:alpha"));
    assert!(expanded.contains("/skill:beta"));
    assert!(!expanded.contains("description:"));
}

#[test]
fn unknown_mentions_stay_literal_and_manual_skills_can_be_invoked() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("skills/manual/SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        "---\nname: manual\ndescription: manual skill\ndisable_model_invocation: true\n---\nMANUAL BODY",
    )
    .unwrap();
    let config = Config {
        workspace: root.path().into(),
        ..Default::default()
    };
    let (expanded, loaded) =
        spore_harness::resources::expand_mentions(&config, "Use /skill:manual /skill:missing");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "manual");
    assert!(expanded.contains("MANUAL BODY"));
    assert!(expanded.contains("/skill:missing"));
    assert!(expanded.contains("/skill:manual"));

    let (unchanged, none) =
        spore_harness::resources::expand_mentions(&config, "Plain prompt /skill:missing");
    assert_eq!(unchanged, "Plain prompt /skill:missing");
    assert!(none.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn an_unchanged_skill_file_is_parsed_once_and_a_changed_file_is_reloaded() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    stage_skill(&workspace, "skills/foo/SKILL.md", "foo");
    let config = Config {
        workspace: workspace.clone(),
        ..Default::default()
    };
    let tool = Resources::new(config);
    let file = workspace.join("skills/foo/SKILL.md");
    let path = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
    // SAFETY: the descriptor and path are valid for the watched file.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: fd is valid and path is a NUL-terminated path.
    let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) };
    assert!(watch >= 0);
    assert_eq!(tool.invoke_manual("foo").unwrap().text, "foo body.");
    assert_eq!(tool.invoke_manual("foo").unwrap().text, "foo body.");
    let mut count = 0usize;
    let mut buffer = [0u8; 4096];
    loop {
        // SAFETY: buffer is writable and fd was opened non-blocking.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        let mut offset = 0usize;
        while offset < read as usize {
            // SAFETY: the buffer contains complete inotify records.
            let event = unsafe {
                std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<libc::inotify_event>())
            };
            if event.mask & libc::IN_OPEN != 0 {
                count += 1;
            }
            offset += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
        }
    }
    // SAFETY: fd was created by inotify_init1 and is no longer needed.
    unsafe { libc::close(fd) };
    assert_eq!(count, 1);

    std::thread::sleep(std::time::Duration::from_millis(10));
    let replacement = "---\nname: foo\ndescription: foo description\n---\nbar body.";
    std::fs::write(&file, replacement).unwrap();
    let invocation = tool.invoke_manual("foo").unwrap();
    assert_eq!(invocation.text, "bar body.");
    assert_eq!(
        invocation.sha256,
        format!("{:x}", Sha256::digest(replacement.as_bytes()))
    );
}
